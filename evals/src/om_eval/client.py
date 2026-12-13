"""Async three-plane O-Machine client (`ControlClient`, `DataClient`, `SignalRecorder`, `OmCliRunner`)."""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx
import websockets

from om_eval.models import ExchangeRecord


class ControlRpcError(RuntimeError):
    """Raised when `POST /v1/control` returns HTTP error or `ok: false`."""

    def __init__(self, op: str, detail: str) -> None:
        super().__init__(f"control RPC '{op}' failed: {detail}")
        self.op = op
        self.detail = detail


class ControlClient:
    """Typed async client for O-Machine Control Plane (`POST /v1/control`)."""

    def __init__(self, endpoint: str, token: str, timeout: float = 60.0) -> None:
        self.endpoint = endpoint.rstrip("/")
        self.token = token
        self._http = httpx.AsyncClient(
            base_url=self.endpoint,
            headers={"Authorization": f"Bearer {token}"},
            timeout=timeout,
        )

    async def close(self) -> None:
        await self._http.aclose()

    async def readyz(self) -> bool:
        try:
            resp = await self._http.get("/readyz", timeout=3.0)
            return resp.status_code == 200
        except httpx.HTTPError:
            return False

    async def call(self, op: str, payload: dict[str, Any] | None = None) -> dict[str, Any]:
        body: dict[str, Any] = {"op": op, "payload": payload if payload is not None else {}}
        resp = await self._http.post("/v1/control", json=body)
        if resp.status_code >= 400:
            raise ControlRpcError(op, f"HTTP {resp.status_code}: {resp.text[:400]}")
        data = resp.json()
        if not data.get("ok"):
            raise ControlRpcError(op, json.dumps(data.get("payload"), ensure_ascii=False))
        result = data.get("payload")
        return result if isinstance(result, dict) else {"value": result}

    async def status(self) -> dict[str, Any]:
        return await self.call("status")

    async def config_get(self) -> dict[str, Any]:
        return await self.call("config.get")

    async def config_patch(self, patch: dict[str, Any]) -> dict[str, Any]:
        return await self.call("config.patch", patch)

    async def trace_list(
        self, kind_prefix: str | None = None, limit: int = 1000
    ) -> list[dict[str, Any]]:
        payload: dict[str, Any] = {"limit": limit}
        if kind_prefix:
            payload["kind_prefix"] = kind_prefix
        res = await self.call("trace.list", payload)
        return list(res.get("traces", []))

    async def usage_list(self, limit: int = 1000) -> list[dict[str, Any]]:
        res = await self.call("usage.list", {"limit": limit})
        return list(res.get("records", []))

    async def usage_summary(self) -> dict[str, Any]:
        res = await self.call("usage.summary")
        return dict(res.get("summary", {}))

    async def event_list(
        self, timeline: str = "foreground", since_id: int | None = None, limit: int = 500
    ) -> list[dict[str, Any]]:
        payload: dict[str, Any] = {"timeline": timeline, "limit": limit}
        if since_id is not None:
            payload["since_id"] = since_id
        res = await self.call("event.list", payload)
        return list(res.get("events", []))

    async def timeline_cancel(
        self, source_id: str | None = None, turn_id: int | None = None
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {}
        if source_id is not None:
            payload["source_id"] = source_id
        if turn_id is not None:
            payload["turn_id"] = turn_id
        return await self.call("timeline.cancel", payload)

    async def timeline_context(
        self, timeline: str = "foreground", include_summary: bool = False
    ) -> dict[str, Any]:
        return await self.call(
            "timeline.context",
            {"timeline": timeline, "include_summary": include_summary},
        )

    async def timeline_compact(
        self,
        timeline: str = "foreground",
        keep_recent: int | None = None,
        instructions: str | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"timeline": timeline}
        if keep_recent is not None:
            payload["keep_recent"] = keep_recent
        if instructions is not None:
            payload["instructions"] = instructions
        return await self.call("timeline.compact", payload)

    async def bot_spawn(
        self,
        name: str,
        role: str,
        instructions: str | None = None,
        parts: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        payload: dict[str, Any] = {"name": name, "role": role}
        if instructions is not None:
            payload["instructions"] = instructions
        if parts is not None:
            payload["parts"] = parts
        res = await self.call("bot.spawn", payload)
        return dict(res.get("bot", {}))

    async def bot_query(self, limit: int = 50) -> list[dict[str, Any]]:
        res = await self.call("bot.query", {"limit": limit})
        return list(res.get("items", []))

    async def bot_get(self, bot_id: str) -> dict[str, Any]:
        res = await self.call("bot.get", {"bot_id": bot_id})
        return dict(res.get("bot", {}))


def _ws_url(http_endpoint: str, path: str) -> str:
    base = http_endpoint.rstrip("/")
    if base.startswith("https://"):
        ws_base = "wss://" + base[len("https://") :]
    elif base.startswith("http://"):
        ws_base = "ws://" + base[len("http://") :]
    else:
        ws_base = base
    return f"{ws_base}{path}"


def _extract_parts_text(parts: list[dict[str, Any]]) -> str:
    chunks: list[str] = []
    for part in parts:
        if part.get("type") == "text":
            txt = part.get("text", "")
            if txt:
                chunks.append(txt)
    return "".join(chunks)


def _extract_send_event_id(parts: list[dict[str, Any]]) -> int | None:
    for part in parts:
        if part.get("type") != "text":
            continue
        raw = part.get("text", "")
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if isinstance(parsed, dict):
            ev_id = parsed.get("event_id")
            if isinstance(ev_id, int) and ev_id > 0:
                return ev_id
    return None


@dataclass
class SubmissionHandle:
    """Async handle for one message submitted over `DataClient`."""

    client: DataClient
    label: str
    idempotency_key: str
    prompt: str
    priority: str
    reply_to: int | None
    submitted_at_ms: float

    async def wait_ack(self, timeout: float = 15.0) -> int:
        return await self.client._wait_ack(self.idempotency_key, timeout)

    async def wait_bound(self, timeout: float = 30.0) -> int:
        return await self.client._wait_bound(self.idempotency_key, timeout)

    async def wait(self, timeout: float = 120.0) -> ExchangeRecord:
        return await self.client._wait_settled(self, timeout)


class DataClient:
    """Full-duplex `WS /v1/data` client supporting concurrent overlapping turns on one channel."""

    def __init__(
        self,
        endpoint: str,
        token: str,
        source_id: str,
        t0_monotonic: float,
        kind: str = "cli",
    ) -> None:
        self.endpoint = endpoint
        self.token = token
        self.source_id = source_id
        self.t0_monotonic = t0_monotonic
        self.kind = kind
        self._ws: Any = None
        self._reader_task: asyncio.Task[None] | None = None
        self._cond = asyncio.Condition()
        self._closed = False
        self._reader_error: str | None = None

        self.observed_events: list[dict[str, Any]] = []
        self.observed_stream_frames: list[dict[str, Any]] = []

        self._acks: dict[str, int] = {}
        self._event_to_turn: dict[int, int] = {}
        self._coalesced_into: dict[int, int] = {}
        self._ended_turns: set[int] = set()
        self._turn_errors: dict[int, str] = {}
        self._sent_events_by_turn: dict[int, list[int]] = {}
        self._events_by_id: dict[int, dict[str, Any]] = {}
        self._turn_first_reply_ms: dict[int, float] = {}
        self._turn_end_ms: dict[int, float] = {}

    def _now_ms(self) -> float:
        return (time.monotonic() - self.t0_monotonic) * 1000.0

    async def connect(self) -> None:
        url = _ws_url(self.endpoint, f"/v1/data?kind={self.kind}")
        self._ws = await websockets.connect(
            url,
            additional_headers={"Authorization": f"Bearer {self.token}"},
            subprotocols=["o-machine.v1"],
            max_size=8 * 1024 * 1024,
        )
        self._reader_task = asyncio.create_task(self._read_loop())

    async def close(self) -> None:
        self._closed = True
        if self._ws is not None:
            with contextlib.suppress(Exception):
                await self._ws.close()
        if self._reader_task is not None:
            self._reader_task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await self._reader_task
        async with self._cond:
            self._cond.notify_all()

    async def submit(
        self,
        prompt: str,
        *,
        label: str,
        priority: str = "high",
        reply_to: int | None = None,
        idempotency_key: str | None = None,
    ) -> SubmissionHandle:
        if self._ws is None:
            raise RuntimeError("DataClient is not connected")
        key = idempotency_key or f"eval-{uuid.uuid4().hex[:16]}"
        frame: dict[str, Any] = {
            "type": "send",
            "idempotency_key": key,
            "parts": [{"type": "text", "text": prompt}],
            "priority": priority,
        }
        if reply_to is not None:
            frame["reply_to"] = reply_to
        submitted_at_ms = self._now_ms()
        await self._ws.send(json.dumps(frame))
        return SubmissionHandle(
            client=self,
            label=label,
            idempotency_key=key,
            prompt=prompt,
            priority=priority,
            reply_to=reply_to,
            submitted_at_ms=submitted_at_ms,
        )

    async def send_cancel(self) -> None:
        if self._ws is None:
            raise RuntimeError("DataClient is not connected")
        await self._ws.send(json.dumps({"type": "cancel"}))

    def _resolve_chain(self, turn_id: int) -> int:
        cur = turn_id
        for _ in range(32):
            nxt = self._coalesced_into.get(cur)
            if nxt is None or nxt == cur:
                break
            cur = nxt
        return cur

    def _bound_turn_for_key(self, idempotency_key: str) -> int | None:
        ev_id = self._acks.get(idempotency_key)
        if ev_id is None:
            return None
        initial = self._event_to_turn.get(ev_id)
        if initial is None:
            return None
        return self._resolve_chain(initial)

    async def _wait_ack(self, idempotency_key: str, timeout: float) -> int:
        async def _poll() -> int:
            async with self._cond:
                while idempotency_key not in self._acks:
                    if self._closed or self._reader_error:
                        raise RuntimeError(
                            f"DataClient closed before Ack for {idempotency_key}: {self._reader_error}"
                        )
                    await self._cond.wait()
                return self._acks[idempotency_key]

        return await asyncio.wait_for(_poll(), timeout=timeout)

    async def _wait_bound(self, idempotency_key: str, timeout: float) -> int:
        async def _poll() -> int:
            async with self._cond:
                while True:
                    tid = self._bound_turn_for_key(idempotency_key)
                    if tid is not None:
                        return tid
                    if self._closed or self._reader_error:
                        raise RuntimeError(
                            f"DataClient closed before TrajectoryBound for {idempotency_key}: {self._reader_error}"
                        )
                    await self._cond.wait()

        return await asyncio.wait_for(_poll(), timeout=timeout)

    async def _wait_settled(self, handle: SubmissionHandle, timeout: float) -> ExchangeRecord:
        async def _poll() -> tuple[int, int]:
            async with self._cond:
                while True:
                    ev_id = self._acks.get(handle.idempotency_key)
                    tid = self._bound_turn_for_key(handle.idempotency_key)
                    if (
                        ev_id is not None
                        and tid is not None
                        and tid in self._ended_turns
                        and tid not in self._coalesced_into
                    ):
                        return ev_id, tid
                    if self._closed or self._reader_error:
                        raise RuntimeError(
                            f"DataClient closed before turn settled for '{handle.label}': {self._reader_error}"
                        )
                    await self._cond.wait()

        ack_id, final_turn_id = await asyncio.wait_for(_poll(), timeout=timeout)
        sent_ids = list(self._sent_events_by_turn.get(final_turn_id, []))
        reply_texts: list[str] = []
        for eid in sent_ids:
            ev = self._events_by_id.get(eid)
            if ev is not None:
                kind = ev.get("kind", {})
                if kind.get("type") == "assistant":
                    reply_texts.append(_extract_parts_text(kind.get("parts", [])))
        completed_ms = self._turn_end_ms.get(final_turn_id, self._now_ms())
        return ExchangeRecord(
            label=handle.label,
            source_id=self.source_id,
            prompt=handle.prompt,
            priority=handle.priority,
            reply_to=handle.reply_to,
            submitted_at_ms=round(handle.submitted_at_ms, 2),
            ack_event_id=ack_id,
            bound_turn_id=final_turn_id,
            first_reply_at_ms=(
                round(self._turn_first_reply_ms[final_turn_id], 2)
                if final_turn_id in self._turn_first_reply_ms
                else None
            ),
            completed_at_ms=round(completed_ms, 2),
            latency_ms=round(max(0.0, completed_ms - handle.submitted_at_ms), 2),
            reply_event_ids=sent_ids,
            reply_texts=reply_texts,
            error=self._turn_errors.get(final_turn_id),
        )

    async def _read_loop(self) -> None:
        try:
            async for raw in self._ws:
                t_ms = self._now_ms()
                frame = json.loads(raw)
                ftype = frame.get("type")
                async with self._cond:
                    if ftype == "ack":
                        self._acks[frame["idempotency_key"]] = int(frame["event_id"])
                    elif ftype == "event":
                        ev = frame["event"]
                        self.observed_events.append(ev)
                        ev_id = int(ev["id"])
                        self._events_by_id[ev_id] = ev
                    elif ftype == "stream":
                        self.observed_stream_frames.append({"t_ms": round(t_ms, 2), **frame})
                        turn_id = int(frame.get("turn_id", 0))
                        sf = frame.get("frame", {})
                        st = sf.get("type")
                        if st == "trajectory_bound" and turn_id > 0:
                            for trig in sf.get("triggers", []):
                                cev = trig.get("channel_event_id")
                                if isinstance(cev, int) and cev > 0:
                                    self._event_to_turn[cev] = turn_id
                        elif st == "trajectory_coalesced" and turn_id > 0:
                            into = int(sf.get("into_turn_id", 0))
                            if into > 0:
                                self._coalesced_into[turn_id] = into
                        elif (
                            st == "capability_result"
                            and turn_id > 0
                            and sf.get("name") == "send"
                            and not sf.get("staged", False)
                            and not sf.get("is_error", False)
                        ):
                            ev_id = _extract_send_event_id(sf.get("parts", []))
                            if ev_id is not None:
                                bucket = self._sent_events_by_turn.setdefault(turn_id, [])
                                if ev_id not in bucket:
                                    bucket.append(ev_id)
                                self._turn_first_reply_ms.setdefault(turn_id, t_ms)
                        elif st == "error" and turn_id > 0:
                            self._turn_errors[turn_id] = (
                                f"{sf.get('code', 'error')}: {sf.get('message', '')}"
                            )
                        elif st == "end" and turn_id > 0:
                            self._ended_turns.add(turn_id)
                            self._turn_end_ms[turn_id] = t_ms
                    self._cond.notify_all()
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            if not self._closed:
                self._reader_error = str(exc)
            async with self._cond:
                self._cond.notify_all()


class SignalRecorder:
    """Background `WS /v1/signal` recorder stamping every kernel signal with `t_ms`."""

    def __init__(self, endpoint: str, token: str, t0_monotonic: float) -> None:
        self.endpoint = endpoint
        self.token = token
        self.t0_monotonic = t0_monotonic
        self.records: list[dict[str, Any]] = []
        self.lagged_events: list[dict[str, Any]] = []
        self._ws: Any = None
        self._task: asyncio.Task[None] | None = None
        self._cond = asyncio.Condition()
        self._closing = False

    def _now_ms(self) -> float:
        return (time.monotonic() - self.t0_monotonic) * 1000.0

    async def connect(self) -> None:
        self._closing = False
        url = _ws_url(self.endpoint, "/v1/signal")
        self._ws = await websockets.connect(
            url,
            additional_headers={"Authorization": f"Bearer {self.token}"},
            subprotocols=["o-machine.v1"],
            max_size=8 * 1024 * 1024,
        )
        await self._ws.send(json.dumps({"type": "subscribe", "filter": {}}))
        ack_raw = await asyncio.wait_for(self._ws.recv(), timeout=10.0)
        ack = json.loads(ack_raw)
        if ack.get("type") != "subscribed":
            raise RuntimeError(f"Unexpected WS /v1/signal handshake frame: {ack}")
        self._task = asyncio.create_task(self._read_loop())

    async def close(self) -> None:
        self._closing = True
        if self._ws is not None:
            with contextlib.suppress(Exception):
                await self._ws.close()
            self._ws = None
        if self._task is not None:
            self._task.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await self._task
            self._task = None
        async with self._cond:
            self._cond.notify_all()

    async def wait_for(
        self, predicate: Callable[[dict[str, Any]], bool], timeout: float = 30.0
    ) -> dict[str, Any]:
        async def _poll() -> dict[str, Any]:
            async with self._cond:
                while True:
                    for rec in self.records:
                        if predicate(rec):
                            return rec
                    await self._cond.wait()

        return await asyncio.wait_for(_poll(), timeout=timeout)

    def write_jsonl(self, path: Path) -> None:
        with path.open("w", encoding="utf-8") as f:
            for rec in self.records:
                f.write(json.dumps(rec, ensure_ascii=False) + "\n")

    async def _read_loop(self) -> None:
        try:
            async for raw in self._ws:
                t_ms = round(self._now_ms(), 2)
                epoch_ms = int(time.time() * 1000)
                frame = json.loads(raw)
                ftype = frame.get("type")
                async with self._cond:
                    if ftype == "signal":
                        self.records.append(
                            {
                                "t_ms": t_ms,
                                "epoch_ms": epoch_ms,
                                "signal": frame["signal"],
                            }
                        )
                    elif ftype == "lagged":
                        self.lagged_events.append({"t_ms": t_ms, **frame})
                    self._cond.notify_all()
        except asyncio.CancelledError:
            raise
        except Exception:
            if not self._closing:
                async with self._cond:
                    self._cond.notify_all()


@dataclass
class CliResult:
    returncode: int
    stdout: str
    stderr: str
    duration_ms: float


class OmCliRunner:
    """Async subprocess runner for the real shipped `om` binary."""

    def __init__(
        self,
        om_bin: Path,
        *,
        cli_dir: Path | None = None,
        endpoint: str | None = None,
        token: str | None = None,
    ) -> None:
        self.om_bin = om_bin
        self.cli_dir = cli_dir
        self.endpoint = endpoint
        self.token = token

    async def run(self, *args: str, timeout: float = 120.0) -> CliResult:
        cmd: list[str] = [str(self.om_bin)]
        if self.cli_dir is not None:
            cmd.extend(["--cli-dir", str(self.cli_dir)])
        elif self.endpoint is not None and self.token is not None:
            cmd.extend(["--endpoint", self.endpoint, "--token", self.token])
        cmd.extend(args)

        t0 = time.monotonic()
        proc = await asyncio.create_subprocess_exec(
            *cmd,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            env={**os.environ, "NO_COLOR": "1"},
        )
        try:
            stdout_b, stderr_b = await asyncio.wait_for(proc.communicate(), timeout=timeout)
        except TimeoutError:
            proc.kill()
            await proc.wait()
            raise
        duration_ms = round((time.monotonic() - t0) * 1000.0, 2)
        return CliResult(
            returncode=proc.returncode if proc.returncode is not None else -1,
            stdout=stdout_b.decode("utf-8", errors="replace"),
            stderr=stderr_b.decode("utf-8", errors="replace"),
            duration_ms=duration_ms,
        )
