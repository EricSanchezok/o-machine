"""Isolated per-scenario `oms` daemon sandbox lifecycle (init, boot, pair, restart, teardown)."""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import re
import signal
import socket
import tempfile
import time
from pathlib import Path
from typing import Any

from om_eval.client import ControlClient, DataClient, OmCliRunner, SignalRecorder
from om_eval.config import EvalConfig

PAIR_URI_RE = re.compile(r"om://p/[A-Za-z0-9_-]+")


def _allocate_free_port(host: str = "127.0.0.1") -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind((host, 0))
        return int(s.getsockname()[1])


def _render_oms_config_toml(cfg: EvalConfig, bind_addr: str) -> str:
    """Renders a strict `apps/server` `config.toml` matching `DaemonConfig` (`deny_unknown_fields`)."""
    fc = cfg.foreground
    oc = cfg.oracle
    lines = [
        "schema_version = 1",
        "",
        "[server]",
        f'bind = "{bind_addr}"',
        f'advertised_endpoints = ["http://{bind_addr}"]',
        "",
        "[storage]",
        f'backend = "{cfg.server.storage}"',
        "",
        "[logging]",
        f'level = "{cfg.server.log_level}"',
        'format = "compact"',
        "",
        "[kernel]",
        f'default_model = "{oc.default_model}"',
        f'bot_model = "{oc.bot_model}"',
        *([f'utility_model = "{oc.utility_model}"'] if oc.utility_model is not None else []),
        f'arbiter_model = "{oc.arbiter_model}"',
        *(
            [f'default_reasoning_effort = "{oc.default_reasoning_effort}"']
            if oc.default_reasoning_effort is not None
            else []
        ),
        *(
            [f'bot_reasoning_effort = "{oc.bot_reasoning_effort}"']
            if oc.bot_reasoning_effort is not None
            else []
        ),
        *(
            [f'utility_reasoning_effort = "{oc.utility_reasoning_effort}"']
            if oc.utility_reasoning_effort is not None
            else []
        ),
        *(
            [f'arbiter_reasoning_effort = "{oc.arbiter_reasoning_effort}"']
            if oc.arbiter_reasoning_effort is not None
            else []
        ),
        "",
        "[kernel.foreground_concurrency]",
        f"max_concurrent_trajectories = {fc.max_concurrent_trajectories}",
        f"max_rebase_retries = {fc.max_rebase_retries}",
        f"arrival_conflict_threshold = {fc.arrival_conflict_threshold}",
        f"validation_conflict_threshold = {fc.validation_conflict_threshold}",
        "",
        "[oracle]",
        f"discover_from_env = {'true' if oc.discover_from_env else 'false'}",
    ]
    # Emit an explicit provider entry whenever env auto-discovery is disabled or a custom
    # base_url/provider override is requested; keep secrets strictly as `${ENV_VAR}` placeholders.
    needs_explicit_provider = (
        not oc.discover_from_env
        or oc.provider != "deepseek"
        or oc.base_url.rstrip("/") != "https://api.deepseek.com"
    )
    if needs_explicit_provider:
        lines.extend(
            [
                "",
                f"[oracle.providers.{oc.provider}]",
                f'protocol = "{oc.protocol}"',
                f'base_url = "{oc.base_url}"',
                f'api_key = "${{{oc.api_key_env}}}"',
            ]
        )
    lines.append("")
    return "\n".join(lines)


class OmsSandbox:
    """Self-contained ephemeral `oms` server + paired CLI + three-plane clients for one scenario."""

    def __init__(self, cfg: EvalConfig, artifact_dir: Path) -> None:
        self.cfg = cfg
        self.artifact_dir = artifact_dir
        self.artifact_dir.mkdir(parents=True, exist_ok=True)
        self.oms_bin = cfg.resolve_binary("oms")
        self.om_bin = cfg.resolve_binary("om")
        self.t0_monotonic = time.monotonic()

        self._tmp = tempfile.TemporaryDirectory(prefix="om-eval-")
        self.root_dir = Path(self._tmp.name)
        self.data_dir = self.root_dir / "oms-data"
        self.cli_dir = self.root_dir / "om-cli"
        self.log_path = self.artifact_dir / "oms.log"

        self.port = _allocate_free_port(cfg.server.bind_host)
        self.bind_addr = f"{cfg.server.bind_host}:{self.port}"
        self.endpoint = f"http://{self.bind_addr}"

        self._proc: asyncio.subprocess.Process | None = None
        self._log_task: asyncio.Task[None] | None = None
        self._log_fp: Any = None
        self._pair_uri_future: asyncio.Future[str] | None = None

        self.admin_cli = OmCliRunner(self.om_bin, cli_dir=self.cli_dir)
        self.main_source_id = "cli:eval-main"
        self.main_token: str = ""
        self.control: ControlClient | None = None
        self.signals: SignalRecorder | None = None
        self._data_clients: list[DataClient] = []

    def now_ms(self) -> float:
        return round((time.monotonic() - self.t0_monotonic) * 1000.0, 2)

    async def start(self) -> None:
        """Initializes data-dir, boots `oms serve`, pairs CLI, mints token, and starts `SignalRecorder`."""
        self.cfg.require_api_key()
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.cli_dir.mkdir(parents=True, exist_ok=True)

        # 1. Initialize identity + layout non-interactively.
        init_proc = await asyncio.create_subprocess_exec(
            str(self.oms_bin),
            "init",
            "--non-interactive",
            "--data-dir",
            str(self.data_dir),
            "--bind",
            self.bind_addr,
            "--storage",
            self.cfg.server.storage,
            "--default-model",
            self.cfg.oracle.default_model,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
            env={**os.environ, "NO_COLOR": "1"},
        )
        out_b, err_b = await asyncio.wait_for(init_proc.communicate(), timeout=30.0)
        if init_proc.returncode != 0:
            raise RuntimeError(
                f"oms init failed ({init_proc.returncode}): "
                f"{err_b.decode(errors='replace')} {out_b.decode(errors='replace')}"
            )

        # 2. Write exact deterministic config.toml (no secrets persisted).
        (self.data_dir / "config.toml").write_text(
            _render_oms_config_toml(self.cfg, self.bind_addr), encoding="utf-8"
        )

        # 3. Boot `oms serve` and wait for pairing URI + `/readyz`.
        self._log_fp = self.log_path.open("w", encoding="utf-8")
        await self._spawn_oms(with_pair=True)
        assert self._pair_uri_future is not None
        pair_uri = await asyncio.wait_for(self._pair_uri_future, timeout=20.0)
        await self._wait_readyz(timeout=20.0)

        # 4. Pair admin CLI profile & mint full bearer token for API clients.
        join_res = await self.admin_cli.run(
            "pair", "join", pair_uri, "--name", "eval", "--source", "cli:eval-admin", "--json"
        )
        if join_res.returncode != 0:
            raise RuntimeError(f"om pair join failed: {join_res.stderr}\n{join_res.stdout}")

        self.main_token = await self.mint_token(self.main_source_id, planes="full")
        self.control = ControlClient(self.endpoint, self.main_token)
        self.signals = SignalRecorder(self.endpoint, self.main_token, self.t0_monotonic)
        await self.signals.connect()

    async def mint_token(self, source_id: str, planes: str = "full") -> str:
        """Mints a real scoped bearer token via `om token create --json`."""
        res = await self.admin_cli.run(
            "token", "create", "--source", source_id, "--planes", planes, "--json"
        )
        if res.returncode != 0:
            raise RuntimeError(f"om token create ({source_id}) failed: {res.stderr}\n{res.stdout}")
        parsed = json.loads(res.stdout)
        token = parsed.get("token", "")
        if not token:
            raise RuntimeError(f"om token create returned no token field: {parsed}")
        return str(token)

    async def open_data_client(
        self,
        *,
        source_id: str | None = None,
        token: str | None = None,
        kind: str = "cli",
    ) -> DataClient:
        """Opens and registers a managed `WS /v1/data` client (auto-closed on teardown)."""
        sid = source_id or self.main_source_id
        tok = token or self.main_token
        client = DataClient(self.endpoint, tok, sid, self.t0_monotonic, kind=kind)
        await client.connect()
        self._data_clients.append(client)
        return client

    async def restart(self) -> float:
        """Gracefully terminates `oms` (`SIGTERM`) and restarts it on the exact same `data_dir`."""
        # Close active WS clients cleanly before bounce; callers re-open DataClients as needed.
        for dc in list(self._data_clients):
            await dc.close()
        self._data_clients.clear()
        if self.signals is not None:
            await self.signals.close()

        await self._stop_oms()
        if self._log_fp is not None:
            self._log_fp.write("\n=== OMS RESTART ===\n")
            self._log_fp.flush()

        t_restart = time.monotonic()
        await self._spawn_oms(with_pair=False)
        await self._wait_readyz(timeout=20.0)
        recovery_ms = round((time.monotonic() - t_restart) * 1000.0, 2)

        if self.signals is not None:
            await self.signals.connect()
        return recovery_ms

    async def wait_idle(
        self, timeout: float | None = None, *, wait_bots: bool = False
    ) -> dict[str, Any]:
        """Polls `status` until Foreground (and optionally Bots) settle cleanly to idle."""
        assert self.control is not None
        deadline = time.monotonic() + (
            timeout if timeout is not None else self.cfg.run.settle_timeout_secs
        )
        last_status: dict[str, Any] = {}
        while time.monotonic() < deadline:
            last_status = await self.control.status()
            m = last_status.get("metrics", {})
            fg_idle = (not m.get("foreground_busy", False)) and int(
                m.get("foreground_inbox_depth", 0)
            ) == 0
            bots_idle = (not wait_bots) or int(m.get("active_bots", 0)) == 0
            if fg_idle and bots_idle:
                # Brief grace tick so final post-commit traces/signals flush.
                await asyncio.sleep(0.25)
                return await self.control.status()
            await asyncio.sleep(0.25)
        return last_status

    async def close(self) -> None:
        for dc in list(self._data_clients):
            await dc.close()
        self._data_clients.clear()
        if self.signals is not None:
            await self.signals.close()
        if self.control is not None:
            await self.control.close()
        await self._stop_oms()
        if self._log_fp is not None:
            self._log_fp.close()
            self._log_fp = None
        self._tmp.cleanup()

    def read_log_text(self) -> str:
        if self.log_path.is_file():
            return self.log_path.read_text(encoding="utf-8", errors="replace")
        return ""

    async def _spawn_oms(self, *, with_pair: bool) -> None:
        loop = asyncio.get_running_loop()
        self._pair_uri_future = loop.create_future() if with_pair else None
        cmd = [
            str(self.oms_bin),
            "serve",
            "--data-dir",
            str(self.data_dir),
            "--pair" if with_pair else "--no-pair",
        ]
        self._proc = await asyncio.create_subprocess_exec(
            *cmd,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.STDOUT,
            env={**os.environ, "NO_COLOR": "1"},
        )
        self._log_task = asyncio.create_task(self._pump_oms_output())

    async def _pump_oms_output(self) -> None:
        assert self._proc is not None and self._proc.stdout is not None
        try:
            while True:
                line_b = await self._proc.stdout.readline()
                if not line_b:
                    break
                line = line_b.decode("utf-8", errors="replace")
                if self._log_fp is not None:
                    self._log_fp.write(line)
                    self._log_fp.flush()
                if self._pair_uri_future is not None and not self._pair_uri_future.done():
                    match = PAIR_URI_RE.search(line)
                    if match:
                        self._pair_uri_future.set_result(match.group(0))
        except asyncio.CancelledError:
            raise
        except Exception as exc:
            if self._pair_uri_future is not None and not self._pair_uri_future.done():
                self._pair_uri_future.set_exception(exc)

    async def _wait_readyz(self, timeout: float = 20.0) -> None:
        deadline = time.monotonic() + timeout
        async with httpx_client(self.endpoint) as http:
            while time.monotonic() < deadline:
                if self._proc is not None and self._proc.returncode is not None:
                    log_tail = self.read_log_text()[-2000:]
                    raise RuntimeError(
                        f"oms exited prematurely ({self._proc.returncode}) before /readyz:\n{log_tail}"
                    )
                try:
                    resp = await http.get("/readyz", timeout=1.5)
                    if resp.status_code == 200:
                        return
                except Exception:
                    pass
                await asyncio.sleep(0.15)
        raise TimeoutError(f"oms did not become ready on {self.endpoint} within {timeout}s")

    async def _stop_oms(self) -> None:
        if self._proc is not None:
            if self._proc.returncode is None:
                with contextlib.suppress(ProcessLookupError):
                    self._proc.send_signal(signal.SIGTERM)
                try:
                    await asyncio.wait_for(self._proc.wait(), timeout=15.0)
                except TimeoutError:
                    self._proc.kill()
                    await self._proc.wait()
            self._proc = None
        if self._log_task is not None:
            try:
                await asyncio.wait_for(self._log_task, timeout=2.0)
            except (TimeoutError, asyncio.CancelledError, Exception):
                self._log_task.cancel()
            self._log_task = None


def httpx_client(endpoint: str) -> Any:
    import httpx

    return httpx.AsyncClient(base_url=endpoint)
