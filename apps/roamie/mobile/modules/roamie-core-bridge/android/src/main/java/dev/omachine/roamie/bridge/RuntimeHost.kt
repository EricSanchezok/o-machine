// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest
import android.app.Application
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.res.Configuration
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.os.UserManager
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.o_machine_roamie_ffi.*
import java.io.File

private const val RETAINED_MESSAGES_UNDER_PRESSURE = 24u

/** Refcounts active borrows of a runtime handle so shutdown cancels work immediately
 * while close() waits until every in-flight caller exits. */
internal class RuntimeLease<T>(
    private val resource: T,
    private val onShutdown: suspend (T) -> Unit,
    private val onClose: (T) -> Unit,
) {
    private val lock = Any()
    private var active = 1
    private var retiring = false
    private val drained = CompletableDeferred<Unit>()

    fun tryBorrow(): T? = synchronized(lock) {
        if (retiring || active <= 0) return null
        active++
        resource
    }

    fun releaseBorrow() {
        val finished = synchronized(lock) {
            check(active > 0)
            active--
            active == 0
        }
        if (finished) drained.complete(Unit)
    }

    suspend fun retire() = withContext(NonCancellable) {
        val shouldRetire = synchronized(lock) {
            if (retiring) false
            else {
                retiring = true
                true
            }
        }
        if (!shouldRetire) return@withContext
        try {
            runCatching { onShutdown(resource) }
        } finally {
            releaseBorrow()
        }
        drained.await()
        onClose(resource)
    }
}

/** Own the process worker and its single status subscription across screen changes. */
internal class RuntimeHost(
    private val context: Application,
    private val audio: AudioSink,
    private val location: LocationSensor? = null,
    private val changed: () -> Unit,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lifecycle = Mutex()
    private val connectivity = context.getSystemService(ConnectivityManager::class.java)
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = changeDefaultNetwork(network)
        override fun onLost(network: Network) = changeDefaultNetwork(null)
    }
    private val memoryCallbacks = object : ComponentCallbacks2 {
        override fun onConfigurationChanged(newConfig: Configuration) = Unit

        @Deprecated("Only dispatched on older versions of Android")
        override fun onLowMemory() = trimHistory()

        @Suppress("DEPRECATION")
        override fun onTrimMemory(level: Int) {
            // Hiding the UI alone should preserve the reader's scroll position.
            if (level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND ||
                level in ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL until ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
                trimHistory()
            }
        }
    }
    @Volatile private var lease: RuntimeLease<RoamieRuntimeHandle>? = null
    @Volatile private var applicationState = ApplicationState.BACKGROUND
    @Volatile var speechTarget: ResolvedSpeech? = null
    @Volatile var onConnected: (() -> Unit)? = null
    @Volatile var onForeground: (() -> Unit)? = null
    private var status: StatusSubscription? = null
    private var observer: Job? = null
    private var locationTask: Job? = null
    private var observedPath: Network? = null
    @Volatile private var destroyed = false

    private fun facts(): HostState {
        val speech = speechTarget
        val microphone = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        return HostState(
            applicationState,
            if (observedPath == null) NetworkState.OFFLINE else NetworkState.ONLINE,
            DeviceCapabilities(
                VoiceCapabilities(
                    microphone, false,
                    speech?.recognition ?: SpeechAvailability.UNAVAILABLE,
                    speech?.playback ?: SpeechAvailability.UNAVAILABLE,
                ),
                DeviceAlerts(context).permitted(),
            ),
        )
    }

    suspend fun initialize() = lifecycle.withLock {
        if (lease != null) return@withLock
        if (destroyed) throw HostFailure(HostFailureCode.CLOSED)
        RoamieAndroid.initialize(context)
        val root = context.noBackupFilesDir.canonicalFile
        val directories = StorageDirectories(File(root, "data").path,
            File(context.cacheDir.canonicalFile, "media").path, File(root, "logs").path)
        observedPath = connectivity?.activeNetwork
        val worker = NativeSecretVault(AndroidSecretVault(context)).use { vault ->
            RoamieRuntimeHandle.open(directories, vault, facts(), defaultRuntimeConfig(), audio)
        }
        val created = RuntimeLease(worker, { it.shutdown() }, { it.close() })
        try {
            context.registerComponentCallbacks(memoryCallbacks)
            connectivity?.registerDefaultNetworkCallback(networkCallback)
            // Reconcile a change during storage initialization before activating the pairing.
            val initial = connectivity?.activeNetwork
            if (observedPath != initial) {
                observedPath = initial
                worker.updateHost(facts())
            }
            worker.launchPairing()?.use { pairing ->
                try { worker.activate(pairing).close() }
                catch (_: BridgeException.Failed) {
                    // The first snapshot offers reconnection or another pairing.
                }
            }
            val subscription = worker.subscribe()
            status = subscription
            lease = created
            observer = observe(subscription)
            location?.let { sensor ->
                locationTask = scope.launch {
                    try { worker.serveLocation(MobilePlatform.ANDROID, sensor) }
                    catch (_: BridgeException) { /* Optional service ends with this worker. */ }
                }
            }
        } catch (failure: Throwable) {
            lease = null
            withContext(NonCancellable) {
                detachObservers()
                created.retire()
            }
            throw failure
        }
    }

    private fun observe(subscription: StatusSubscription) = scope.launch {
        try {
            var observed: String? = null
            var first = true
            var progress: ProgressCard? = null
            var snapshot = subscription.latest()
            while (isActive) {
                if (first || progress != snapshot.progress) {
                    ProgressSurfaces.publish(context, snapshot.progress)
                    progress = snapshot.progress
                    first = false
                }
                val environment = snapshot.environment
                val connected = if (environment?.application == ApplicationState.FOREGROUND &&
                    environment.data == ConnectionState.CONNECTED &&
                    environment.authentication == AuthenticationState.AUTHENTICATED) {
                    snapshot.version?.sessionId?.generation
                } else null
                if (connected != null && observed != connected) onConnected?.invoke()
                observed = connected
                changed()
                snapshot = subscription.changed()
            }
        } catch (_: BridgeException.Failed) {
            if (isActive) changed()
        }
    }

    suspend fun <T> withRuntime(action: suspend (RoamieRuntimeHandle) -> T): T {
        val current = lease ?: throw HostFailure(if (destroyed) HostFailureCode.CLOSED else HostFailureCode.UNAVAILABLE)
        val worker = current.tryBorrow() ?: throw HostFailure(HostFailureCode.CLOSED)
        try {
            return action(worker)
        } finally {
            current.releaseBorrow()
        }
    }

    private suspend fun tryWithRuntime(action: suspend (RoamieRuntimeHandle) -> Unit) {
        val current = lease ?: return
        val worker = current.tryBorrow() ?: return
        try {
            action(worker)
        } finally {
            current.releaseBorrow()
        }
    }

    fun isForeground(): Boolean = applicationState == ApplicationState.FOREGROUND

    suspend fun <T> withSession(generation: String, action: suspend (SessionHandle) -> T): T =
        withRuntime { worker ->
            val session = worker.currentSession() ?: throw HostFailure(HostFailureCode.STALE_SESSION)
            session.use {
                if (it.id().generation != generation) throw HostFailure(HostFailureCode.STALE_SESSION)
                val value = action(it)
                if (worker.status().version?.sessionId?.generation != generation) throw HostFailure(HostFailureCode.STALE_SESSION)
                value
            }
        }

    // Android may resume the same installation with a fresh network session while
    // the system file picker is open. Check the owner before writing to the URI.
    suspend fun requireExportOwner(instance: String) = lifecycle.withLock {
        withRuntime { worker ->
            val session = worker.currentSession() ?: throw HostFailure(HostFailureCode.STALE_SESSION)
            session.use {
                if (it.pairingInstanceId() != instance) throw HostFailure(HostFailureCode.STALE_SESSION)
                val status = worker.status()
                if (status.version?.sessionId != it.id() ||
                    status.environment?.authentication != AuthenticationState.AUTHENTICATED ||
                    status.environment?.planes?.control != true
                ) throw HostFailure(HostFailureCode.STALE_SESSION)
            }
        }
    }

    /** Resolve the exact installation while holding the selection lock and release every FFI handle. */
    suspend fun withPairing(
        instance: String,
        action: suspend (RoamieRuntimeHandle, PairingHandle) -> Unit,
    ) = lifecycle.withLock {
        withRuntime { worker ->
            val pairings = worker.pairings()
            try {
                val pairing = pairings.firstOrNull { it.instanceId() == instance } ?: throw HostFailure(HostFailureCode.PAIRING_REMOVED)
                action(worker, pairing)
                changed()
            } finally { pairings.forEach { it.close() } }
        }
    }

    suspend fun redeem(uri: String) = lifecycle.withLock {
        withRuntime { worker ->
            worker.pair(uri, MobilePlatform.ANDROID, null).use { worker.activate(it).close() }
            changed()
        }
    }

    private fun changeDefaultNetwork(network: Network?) {
        // Queue on the lifecycle mutex in callback order. Re-reading activeNetwork
        // here can miss a loss or mistake the next connection for the previous one.
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            lifecycle.withLock {
                tryWithRuntime { worker ->
                    if (observedPath == network) return@tryWithRuntime
                    observedPath = network
                    try {
                        worker.updateHost(facts())
                        if (network != null) worker.onNetworkPathChanged()
                    } catch (_: BridgeException) { changed() }
                }
            }
        }
    }

    private fun trimHistory() {
        scope.launch {
            lifecycle.withLock {
                tryWithRuntime { worker ->
                    try { worker.onMemoryWarning(RETAINED_MESSAGES_UNDER_PRESSURE) }
                    catch (_: BridgeException.Failed) { changed() }
                }
            }
        }
    }

    fun transition(next: ApplicationState) {
        if (applicationState == next) return
        applicationState = next
        scope.launch {
            if (next == ApplicationState.FOREGROUND) runCatching { onForeground?.invoke() }
            lifecycle.withLock {
                tryWithRuntime { worker ->
                    try {
                        worker.updateHost(facts())
                        if (isForeground() && context.getSystemService(UserManager::class.java)?.isUserUnlocked == true) {
                            worker.onUnlocked()
                            ProgressSurfaces.refresh(context)
                        }
                    } catch (_: BridgeException) { changed() }
                }
            }
        }
    }

    suspend fun refreshPermissions() = lifecycle.withLock {
        withRuntime { it.updateHost(facts()) }
    }

    private suspend fun detachObservers() {
        context.unregisterComponentCallbacks(memoryCallbacks)
        runCatching { connectivity?.unregisterNetworkCallback(networkCallback) }
        locationTask?.cancelAndJoin()
        locationTask = null
        status?.cancel()
        observer?.cancelAndJoin()
        observer = null
        status?.close()
        status = null
    }

    fun shutdown(beforeRelease: suspend () -> Unit = {}): Job {
        destroyed = true
        return scope.launch {
            try {
                withContext(NonCancellable) {
                    runCatching { beforeRelease() }
                }
                val previous = lifecycle.withLock {
                    val current = lease
                    lease = null
                    if (current != null) detachObservers()
                    current
                }
                previous?.retire()
            } finally {
                scope.cancel()
            }
        }
    }
}
