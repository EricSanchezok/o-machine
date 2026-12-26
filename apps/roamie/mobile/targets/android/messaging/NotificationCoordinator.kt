// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import dev.omachine.roamie.notifications.NotificationTransports
import dev.omachine.roamie.notifications.PlatformEvents
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONArray
import org.json.JSONObject

/** Keep provider callbacks on their original opt-in, including across a machine switch. */
internal class NotificationCoordinator(
    private val context: Application,
    private val host: RuntimeHost,
    private val changed: () -> Unit,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val consent = NotificationConsent(context)
    private val changes = Mutex()
    private val refreshing = mutableSetOf<String>()
    private val origins get() = NotificationTransports.trustedOrigins
    private val alerts = DeviceAlerts(context)

    // A new system grant can activate the first unambiguous, signed route.
    // Existing OS permission alone is not consent to enroll another pairing.
    suspend fun requestInitialPermission(request: suspend () -> Unit) {
        if (origins.isEmpty() || NotificationTransports.automatic(context).isEmpty()) return
        if (consent.requestedPermission || !alerts.needsRuntimePermission()) return
        if (!host.isForeground()) throw HostFailure(HostFailureCode.STALE_OPERATION)
        alerts.ensureChannel()
        try {
            request()
        } catch (failure: HostFailure) {
            if (failure.code != HostFailureCode.PERMISSION_REQUIRED.wire) throw failure
        }
        consent.recordSystemGrant(alerts.permitted())
        host.refreshPermissions()
        changed()
    }

    fun recordPermissionDenial() {
        consent.recordSystemGrant(false)
        changed()
    }

    suspend fun deferReminder(generation: String) = host.withSession(generation) { session ->
        consent.deferReminder(session.pairingInstanceId())
        changed()
    }

    suspend fun settings(generation: String): String = host.withSession(generation) { session ->
        val instance = session.pairingInstanceId()
        val directory = try {
            JSONObject(session.notificationDirectory(origins))
        } catch (failure: Exception) {
            if (failure is CancellationException) throw failure
            JSONObject().put("device", JSONObject(session.notificationSettings()))
                .put("instances", JSONArray()).put("offline", true)
        }
        val distributors = NotificationTransports.distributors(context)
        val choice = consent.get(instance)
        val providerState = choice?.displayedPhase()
        val permitted = alerts.permitted()
        val permission = when {
            permitted -> "granted"
            !consent.requestedPermission && alerts.needsRuntimePermission() -> "undetermined"
            else -> "blocked"
        }
        directory.put("permission", permission)
            .put("initialGrant", consent.hasInitialGrant(instance))
            .put("reminderAt", consent.reminderAt(instance, permitted))
            .put("automatic", JSONArray(NotificationTransports.automatic(context)))
            .put("distributors", JSONArray(distributors))
            .put("distributorNames", JSONObject(NotificationTransports.distributorNames(context, distributors)))
            .put("transport", providerState)
            .put("addressDeadline", choice?.addressDeadline?.takeIf { providerState == "requesting" })
            .put("selectedNamespace", choice?.namespace)
            .put("selectedProvider", choice?.provider).put("selectedDistributor", choice?.distributor)
            .toString()
    }

    suspend fun enable(generation: String, namespace: String, distributor: String?) = changes.withLock {
        alerts.ensureChannel()
        if (!alerts.permitted()) throw HostFailure(HostFailureCode.PERMISSION_REQUIRED)
        host.refreshPermissions()
        host.withSession(generation) { session ->
            val directory = JSONObject(session.notificationDirectory(origins))
            if (directory.getJSONObject("device").getString("registration") == "service_changed") {
                throw HostFailure(HostFailureCode.NOTIFICATION_DISABLE_FIRST)
            }
            val instances = directory.getJSONArray("instances")
            val trusted = (0 until instances.length()).map(instances::getJSONObject).any {
                it.getString("namespace") == namespace && !it.isNull("trusted_origin")
            }
            if (!trusted) throw HostFailure(HostFailureCode.NOTIFICATION_RELAY)
            val id = session.pairingInstanceId()
            val existing = consent.get(id)
            if (existing != null && (existing.namespace != namespace || existing.distributor != distributor)) {
                throw HostFailure(HostFailureCode.NOTIFICATION_DISABLE_FIRST)
            }
            val candidates = if (distributor != null) listOf(NotificationTransports.UNIFIED)
                else NotificationTransports.automatic(context)
            val previouslyReady = existing?.previouslyReady == true || existing?.phase == "ready"
            consent.clearReminder(id)
            if (!request(
                    id, namespace, distributor, candidates,
                    refresh = previouslyReady,
                    previouslyReady = previouslyReady,
                    previousLanguage = existing?.simplifiedChinese,
                )) throw HostFailure(HostFailureCode.NOTIFICATION_UNSUPPORTED)
        }
    }

    private fun request(
        instance: String,
        namespace: String,
        distributor: String?,
        candidates: List<String>,
        refresh: Boolean = false,
        previouslyReady: Boolean = false,
        previousLanguage: Boolean? = null,
    ): Boolean {
        if (refresh) refreshing.add(instance) else refreshing.remove(instance)
        val failurePhase = if (refresh || previouslyReady) "refresh" else "failed"
        for (provider in candidates) {
            val requestId = localId()
            val choice = NotificationConsent.Choice(
                instance = instance,
                namespace = namespace,
                provider = provider,
                distributor = distributor,
                phase = "requesting",
                simplifiedChinese = previousLanguage,
                previouslyReady = previouslyReady,
                requestId = requestId,
            )
            consent.save(choice)
            val started = runCatching {
                NotificationTransports.register(context, provider, instance, distributor)
            }.getOrDefault(false)
            if (started) {
                changed()
                scope.launch {
                    delay(NotificationConsent.ADDRESS_TIMEOUT_MS + 100)
                    changes.withLock {
                        val current = consent.get(instance)
                        if (current != null && current.requestId == requestId && current.expired()) {
                            val timedOutPhase = if (refreshing.remove(instance) || current.previouslyReady) "refresh" else "failed"
                            consent.save(current.copy(phase = timedOutPhase, changedAt = System.currentTimeMillis()))
                            changed()
                        }
                    }
                }
                return true
            }
            consent.save(choice.copy(phase = failurePhase))
        }
        refreshing.remove(instance)
        changed()
        return false
    }

    fun platformResult(choice: NotificationConsent.Choice, kind: String, address: String?) {
        scope.launch {
            changes.withLock {
                val current = consent.get(choice.instance) ?: return@withLock
                if (!choice.matchesCallback(current)) return@withLock
                val isRefresh = refreshing.contains(current.instance) || current.previouslyReady ||
                    current.phase == "ready"
                if (kind == PlatformEvents.FAILED && current.phase == "requesting" && current.distributor == null) {
                    val remaining = NotificationTransports.automatic(context)
                        .dropWhile { it != current.provider }.drop(1)
                    if (remaining.isNotEmpty() && request(
                            current.instance,
                            current.namespace,
                            null,
                            remaining,
                            refresh = isRefresh,
                            previouslyReady = current.previouslyReady,
                            previousLanguage = current.simplifiedChinese,
                        )) {
                        return@withLock
                    }
                }
                val failurePhase = if (isRefresh) "refresh" else "failed"
                val simplifiedChinese = context.useSimplifiedChinese()
                val phase = when {
                    kind != PlatformEvents.ADDRESS || address == null -> failurePhase
                    !host.isForeground() || !alerts.permitted() -> "refresh"
                    else -> submitAddress(current, address, simplifiedChinese, failurePhase)
                }
                refreshing.remove(current.instance)
                val savedLanguage = if (phase == "ready") simplifiedChinese else current.simplifiedChinese
                consent.save(current.copy(
                    phase = phase,
                    changedAt = System.currentTimeMillis(),
                    simplifiedChinese = savedLanguage,
                    previouslyReady = current.previouslyReady || phase == "ready",
                ))
                changed()
            }
        }
    }

    private suspend fun submitAddress(
        choice: NotificationConsent.Choice,
        address: String,
        simplifiedChinese: Boolean,
        failurePhase: String,
    ): String {
        return try {
            host.withRuntime { worker ->
                val active = worker.currentSession() ?: return@withRuntime "refresh"
                active.use { session ->
                    if (session.pairingInstanceId() != choice.instance) return@withRuntime "refresh"
                    session.enrollNotifications(choice.namespace, origins, address, simplifiedChinese)
                }
                "ready"
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) { failurePhase }
    }

    fun confirmIfVisible(instance: String, hint: String): Boolean {
        if (!host.isForeground() || !scope.isActive) return false
        scope.launch {
            try { resolve(hint) }
            catch (cancelled: CancellationException) { throw cancelled }
            catch (_: Exception) {
                if (consent.get(instance) != null) alerts.post(instance, hint)
            }
        }
        return true
    }

    suspend fun resolve(hint: String): String = changes.withLock {
        if (!host.isForeground()) throw HostFailure(HostFailureCode.CANCELLED)
        host.refreshPermissions()
        val result = host.withRuntime { it.acceptNotification(hint, origins) }
        changed()
        result
    }

    suspend fun disable(generation: String): Boolean = changes.withLock {
        host.withSession(generation) { session ->
            val id = session.pairingInstanceId()
            val revoked = session.disableNotifications()
            refreshing.remove(id)
            consent.forget(context, id)
            consent.disableReminder(id)
            changed()
            revoked
        }
    }

    suspend fun forget(instance: String) = changes.withLock {
        refreshing.remove(instance)
        consent.forget(context, instance)
    }

    /** Called on an authenticated foreground transition, never by a timer while asleep. */
    fun refresh() {
        if (consent.all().isEmpty()) return
        scope.launch {
            try {
                changes.withLock {
                    val choice = host.withRuntime { worker ->
                        val active = worker.currentSession() ?: return@withRuntime null
                        active.use { session -> consent.get(session.pairingInstanceId()) }
                    } ?: return@withLock
                    if (!alerts.permitted() || !host.isForeground()) return@withLock
                    if (choice.shouldRefresh(System.currentTimeMillis(), context.useSimplifiedChinese())) {
                        val candidates = if (choice.previouslyReady || choice.distributor != null) {
                            listOf(choice.provider)
                        } else {
                            NotificationTransports.automatic(context).ifEmpty { listOf(choice.provider) }
                        }
                        request(
                            choice.instance,
                            choice.namespace,
                            choice.distributor,
                            candidates,
                            refresh = choice.previouslyReady,
                            previouslyReady = choice.previouslyReady,
                            previousLanguage = choice.simplifiedChinese,
                        )
                    }
                }
            } catch (cancelled: CancellationException) { throw cancelled }
            catch (_: Exception) { changed() }
        }
    }

    suspend fun shutdown() {
        scope.coroutineContext[Job]?.cancelAndJoin()
    }
}
