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
import androidx.core.app.NotificationManagerCompat
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.o_machine_roamie_ffi.*
import java.io.File

private const val RETAINED_MESSAGES_UNDER_PRESSURE = 24u

/** Own the process worker and its single status subscription across screen changes. */
internal class RuntimeHost(
    private val context: Application,
    private val audio: AudioSink,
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
    @Volatile private var runtime: RoamieRuntimeHandle? = null
    @Volatile private var applicationState = ApplicationState.FOREGROUND
    @Volatile var speechAvailable = false
    @Volatile var onConnected: (() -> Unit)? = null
    private var status: StatusSubscription? = null
    private var observer: Job? = null
    private var observedPath: Network? = null
    private var destroyed = false

    private fun facts(): HostState {
        val voice = if (speechAvailable) SpeechAvailability.ONLINE_ONLY else SpeechAvailability.UNAVAILABLE
        val microphone = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        return HostState(
            applicationState,
            if (observedPath == null) NetworkState.OFFLINE else NetworkState.ONLINE,
            DeviceCapabilities(VoiceCapabilities(microphone, false, voice, voice),
                NotificationManagerCompat.from(context).areNotificationsEnabled()),
        )
    }

    suspend fun initialize() = lifecycle.withLock {
        if (runtime != null) return@withLock
        if (destroyed) throw HostFailure("closed")
        RoamieAndroid.initialize(context)
        val root = context.noBackupFilesDir.canonicalFile
        val directories = StorageDirectories(File(root, "data").path,
            File(context.cacheDir.canonicalFile, "media").path, File(root, "logs").path)
        observedPath = connectivity?.activeNetwork
        val worker = NativeSecretVault(AndroidSecretVault(context)).use { vault ->
            RoamieRuntimeHandle.open(directories, vault, facts(), defaultRuntimeConfig(), audio)
        }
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
            runtime = worker
            observer = observe(subscription)
        } catch (failure: Throwable) {
            runtime = null
            withContext(NonCancellable) { release(worker) }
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

    fun current(): RoamieRuntimeHandle = runtime ?: throw HostFailure("unavailable")
    fun isForeground(): Boolean = applicationState == ApplicationState.FOREGROUND

    suspend fun <T> withSession(generation: String, action: suspend (SessionHandle) -> T): T {
        val worker = current()
        val session = worker.currentSession() ?: throw HostFailure("stale_session")
        return session.use {
            if (it.id().generation != generation) throw HostFailure("stale_session")
            val value = action(it)
            if (worker.status().version?.sessionId?.generation != generation) throw HostFailure("stale_session")
            value
        }
    }

    /** Resolve the exact installation while holding the selection lock and release every FFI handle. */
    suspend fun withPairing(
        instance: String,
        action: suspend (RoamieRuntimeHandle, PairingHandle) -> Unit,
    ) = lifecycle.withLock {
        val worker = current()
        val pairings = worker.pairings()
        try {
            val pairing = pairings.firstOrNull { it.instanceId() == instance } ?: throw HostFailure("pairing_removed")
            action(worker, pairing)
            changed()
        } finally { pairings.forEach { it.close() } }
    }

    suspend fun redeem(uri: String) = lifecycle.withLock {
        val worker = current()
        worker.pair(uri, MobilePlatform.ANDROID, null).use { worker.activate(it).close() }
        changed()
    }

    private fun changeDefaultNetwork(network: Network?) {
        // Queue on the lifecycle mutex in callback order. Re-reading activeNetwork
        // here can miss a loss or mistake the next connection for the previous one.
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            lifecycle.withLock {
                val worker = runtime ?: return@withLock
                if (observedPath == network) return@withLock
                observedPath = network
                try {
                    worker.updateHost(facts())
                    if (network != null) worker.onNetworkPathChanged()
                } catch (_: BridgeException) { changed() }
            }
        }
    }

    private fun trimHistory() {
        scope.launch {
            lifecycle.withLock {
                val worker = runtime ?: return@withLock
                try { worker.onMemoryWarning(RETAINED_MESSAGES_UNDER_PRESSURE) }
                catch (_: BridgeException.Failed) { changed() }
            }
        }
    }

    fun transition(next: ApplicationState) {
        if (applicationState == next) return
        applicationState = next
        scope.launch {
            lifecycle.withLock {
                val worker = runtime ?: return@withLock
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

    suspend fun refreshPermissions() = lifecycle.withLock {
        current().updateHost(facts())
    }

    private suspend fun release(worker: RoamieRuntimeHandle) {
        context.unregisterComponentCallbacks(memoryCallbacks)
        runCatching { connectivity?.unregisterNetworkCallback(networkCallback) }
        status?.cancel()
        observer?.cancelAndJoin()
        observer = null
        status?.close()
        status = null
        runCatching { worker.shutdown() }
        worker.close()
    }

    fun shutdown() = scope.launch {
        lifecycle.withLock {
            destroyed = true
            val worker = runtime
            runtime = null
            if (worker != null) release(worker)
        }
        scope.cancel()
    }
}
