"""Ground-truth semantic serializability and uncommitted effect leakage verifier.

Evaluates every committed batch against Equation (2) and Equation (3) in Section 2.3:
  - Semantic serializability: sigma_m == sigma(O*(H_{m-1} || X_m)) over abstract state slots
    and revision intent consistency.
  - Uncommitted effect leakage: A_leak(R) = W_R \\ union_m sigma_m.
"""

from __future__ import annotations

from dataclasses import dataclass

from omachine_experiments.simulation.workload import EffectTiming


@dataclass(frozen=True)
class ActionEffectRecord:
    """One concrete external effect produced by executing a write step."""

    effect_id: int
    source_arrival_id: int
    step_index: int
    effect_timing: EffectTiming
    write_slots: frozenset[int]

    # True if this effect was already released under old intent before an in-batch revision arrived.
    superseded_by_revision: bool = False

    # True if this effect originated from a target arrival during an execution attempt that had
    # neither coalesced its revision nor started on a history snapshot containing its revision.
    emitted_under_superseded_intent: bool = False


@dataclass(frozen=True)
class CommittedBatchRecord:
    """One atomic commit m = (X_m, Delta_m, sigma_m) on the main history."""

    commit_version: int
    commit_time_seconds: float
    snapshot_version: int
    batch_arrival_ids: tuple[int, ...]
    committed_effects: tuple[ActionEffectRecord, ...]
    observed_external_read_versions: dict[int, int]
    observed_external_write_versions: dict[int, int]
    committed_write_slots: frozenset[int]
    is_semantically_serializable: bool


class GroundTruthWorldVerifier:
    """Tracks committed abstract slot versions and verifies serializability & leakage."""

    def __init__(self) -> None:
        self._committed_slot_versions: dict[int, int] = {}
        self._released_effect_ids: set[int] = set()
        self._old_intent_released_effects_by_arrival: dict[int, set[int]] = {}
        self._superseded_released_effect_ids: set[int] = set()
        self._commits: list[CommittedBatchRecord] = []
        self._next_effect_id = 1

    def allocate_effect_id(self) -> int:
        effect_id = self._next_effect_id
        self._next_effect_id += 1
        return effect_id

    def snapshot_slot_version(self, slot_id: int) -> int:
        """Read the current committed version of `slot_id` (0 if never mutated)."""
        return self._committed_slot_versions.get(slot_id, 0)

    def snapshot_all_slot_versions(self) -> dict[int, int]:
        """Return an immutable point-in-time copy of committed slot versions for H_{v_u}."""
        return dict(self._committed_slot_versions)

    def record_released_effect(
        self,
        effect: ActionEffectRecord,
        is_superseded: bool = False,
    ) -> None:
        """Record an irreversible external effect entering W_R."""
        self._released_effect_ids.add(effect.effect_id)
        if effect.emitted_under_superseded_intent or effect.superseded_by_revision or is_superseded:
            self._old_intent_released_effects_by_arrival.setdefault(
                effect.source_arrival_id, set()
            ).add(effect.effect_id)
        if is_superseded or effect.superseded_by_revision:
            self._superseded_released_effect_ids.add(effect.effect_id)

    def old_intent_released_effects_for_arrival(self, arrival_id: int) -> frozenset[int]:
        """Return distinct released effect IDs emitted under pre-revision intent for `arrival_id`."""
        return frozenset(self._old_intent_released_effects_by_arrival.get(arrival_id, ()))

    def mark_released_effects_superseded(self, effect_ids: set[int]) -> None:
        """Mark already-released eager effects as superseded by an arriving mid-flight revision."""
        for effect_id in effect_ids:
            if effect_id in self._released_effect_ids:
                self._superseded_released_effect_ids.add(effect_id)

    def commit_batch(
        self,
        commit_version: int,
        commit_time_seconds: float,
        snapshot_version: int,
        batch_arrival_ids: tuple[int, ...],
        committed_effects: tuple[ActionEffectRecord, ...],
        observed_external_read_versions: dict[int, int],
        observed_external_write_versions: dict[int, int],
        additional_written_slots: frozenset[int] = frozenset(),
    ) -> CommittedBatchRecord:
        """Verify semantic serializability of commit m against H_{m-1} and advance world state."""
        # 1. Check whether any external read slot observed at H_{v_u} changed before commit m.
        stale_read_detected = any(
            self._committed_slot_versions.get(slot_id, 0) != observed_version
            for slot_id, observed_version in observed_external_read_versions.items()
        )

        # 2. Check whether any external write slot touched by this commit changed since H_{v_u}.
        stale_write_detected = any(
            self._committed_slot_versions.get(slot_id, 0) != observed_version
            for slot_id, observed_version in observed_external_write_versions.items()
        )

        # 3. Check whether unpruned superseded actions leaked into sigma_m despite coalesced revision.
        unpruned_superseded_detected = any(
            effect.superseded_by_revision for effect in committed_effects
        )

        is_serializable = not (
            stale_read_detected or stale_write_detected or unpruned_superseded_detected
        )

        # Ensure all effects in sigma_m enter W_R and advance committed slot versions.
        written_slots: set[int] = set(additional_written_slots)
        for effect in committed_effects:
            self.record_released_effect(effect)
            written_slots.update(effect.write_slots)

        for slot_id in written_slots:
            self._committed_slot_versions[slot_id] = (
                self._committed_slot_versions.get(slot_id, 0) + 1
            )

        record = CommittedBatchRecord(
            commit_version=commit_version,
            commit_time_seconds=commit_time_seconds,
            snapshot_version=snapshot_version,
            batch_arrival_ids=batch_arrival_ids,
            committed_effects=committed_effects,
            observed_external_read_versions=dict(observed_external_read_versions),
            observed_external_write_versions=dict(observed_external_write_versions),
            committed_write_slots=frozenset(written_slots),
            is_semantically_serializable=is_serializable,
        )
        self._commits.append(record)
        return record

    @property
    def commits(self) -> tuple[CommittedBatchRecord, ...]:
        return tuple(self._commits)

    @property
    def total_released_effect_count(self) -> int:
        return len(self._released_effect_ids)

    @property
    def leaked_effect_count(self) -> int:
        """Exact |A_leak(R)| = |W_R \\ union_m sigma_m|."""
        committed_effect_ids: set[int] = set()
        for commit in self._commits:
            for effect in commit.committed_effects:
                committed_effect_ids.add(effect.effect_id)
        return len(self._released_effect_ids - committed_effect_ids)

    @property
    def direct_superseded_effect_ids(self) -> frozenset[int]:
        return frozenset(self._superseded_released_effect_ids)

    @property
    def inconsistent_commit_count(self) -> int:
        return sum(1 for commit in self._commits if not commit.is_semantically_serializable)

    @property
    def serializability_violation_rate(self) -> float:
        if not self._commits:
            return 0.0
        return self.inconsistent_commit_count / len(self._commits)
