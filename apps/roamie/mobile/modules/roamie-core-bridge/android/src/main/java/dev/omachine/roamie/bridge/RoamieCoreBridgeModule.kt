// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.withResumed
import uniffi.o_machine_roamie_ffi.ApplicationState
import expo.modules.kotlin.functions.Coroutine
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlin.coroutines.resume

class RoamieCoreBridgeModule : Module() {
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var closed = false
    private fun emit(event: String, data: Map<String, Any>) {
        if (!closed) sendEvent(event, data)
    }

    private val application get() = appContext.reactContext?.applicationContext as? Application
        ?: throw HostFailure("unavailable")
    private val preferences get() = application.devicePreferences
    private val media get() = Incoming.files(application)
    private val input by lazy { DeviceInput(media) { appContext.currentActivity ?: throw HostFailure("unavailable") } }
    private val bots = BotFocus { update -> emit("process", update) }
    private lateinit var host: RuntimeHost
    private lateinit var speech: VoiceCoordinator
    private lateinit var notifications: NotificationCoordinator

    // Expo maps Activity.onPause (including system permission dialogs) to background.
    // Only a stopped window relinquishes its transport. All pauses release the microphone.
    private var window: LifecycleOwner? = null
    private var stops = 0
    private val activityEvents = object : DefaultLifecycleObserver {
        override fun onResume(owner: LifecycleOwner) = host.transition(ApplicationState.FOREGROUND)
        override fun onPause(owner: LifecycleOwner) {
            speech.suspendAudio()
            host.transition(ApplicationState.INACTIVE)
        }
        override fun onStop(owner: LifecycleOwner) {
            stops++
            host.transition(ApplicationState.BACKGROUND)
        }
        override fun onDestroy(owner: LifecycleOwner) {
            if (owner === window) window = null
        }
    }

    private fun observeWindow() {
        val next = appContext.currentActivity as? LifecycleOwner ?: return
        if (next === window) return
        window?.lifecycle?.removeObserver(activityEvents)
        window = next
        next.lifecycle.addObserver(activityEvents)
    }

    private suspend fun permission(name: String) = withContext(Dispatchers.Main) {
        if (application.checkSelfPermission(name) != PackageManager.PERMISSION_GRANTED) {
            val owner = window ?: throw HostFailure("operation_cancelled")
            val previousStops = stops
            val manager = appContext.permissions ?: throw HostFailure("permission_required")
            suspendCancellableCoroutine { continuation ->
                manager.askForPermissions({ if (continuation.isActive) continuation.resume(Unit) }, name)
            }
            if (!manager.hasGrantedPermissions(name)) throw HostFailure("permission_required")
            owner.lifecycle.withResumed {
                if (owner !== window || stops != previousStops) throw HostFailure("operation_cancelled")
                host.transition(ApplicationState.FOREGROUND)
            }
        }
    }

    override fun definition() = ModuleDefinition {
        Name("RoamieCoreBridge")
        Events("changed", "entry", "process", "audio", "notifications")

        View(PhotoThumbnailView::class) {
            Events("onThumbnail")
            Prop("source") { view: PhotoThumbnailView, source: Map<String, String>? ->
                val generation = source?.get("generation")
                val id = source?.get("id")
                val kind = source?.get("kind")
                if (generation == null || id == null || kind == null) {
                    view.bind(null)
                } else {
                    view.bind {
                        host.withSession(generation) { session ->
                            when (kind) {
                                "local" -> media.thumbnail(id)
                                "blob" -> session.cachedPhotoThumbnail(id)
                                else -> null
                            }
                        }
                    }
                }
            }
            OnViewDestroys { view: PhotoThumbnailView -> view.bind(null) }
        }

        OnCreate {
            speech = VoiceCoordinator(application, { host }) { emit("audio", it) }
            host = RuntimeHost(application, speech) { emit("changed", emptyMap<String, Any>()) }
            notifications = NotificationCoordinator(application, host) { emit("notifications", emptyMap<String, Any>()) }
            NotificationReceiver.coordinator = notifications
            host.onConnected = { notifications.refresh() }
            Incoming.notify = { emit("entry", emptyMap<String, Any>()) }
        }
        OnDestroy {
            closed = true
            main.post {
                window?.lifecycle?.removeObserver(activityEvents)
                window = null
            }
            Incoming.notify = null
            if (NotificationReceiver.coordinator === notifications) NotificationReceiver.coordinator = null
            host.onConnected = null
            notifications.close()
            input.close()
            speech.shutdown()
            bots.shutdown()
            host.shutdown()
        }
        OnActivityEntersForeground { main.post { if (!closed) observeWindow() } }
        OnActivityResult { _, payload -> input.onResult(payload) }

        AsyncFunction("initialize") Coroutine { ->
            deviceOperation {
                withContext(Dispatchers.Main.immediate) { observeWindow() }
                host.initialize()
                mapOf("appearance" to preferences.getString("appearance", "system"),
                    "language" to preferences.getString("language", "system"),
                    "voiceInput" to preferences.getString("voiceInput", "dictation"))
            }
        }
        AsyncFunction("readHome") Coroutine { -> deviceOperation { host.current().homeView() } }
        AsyncFunction("nextEntry") { Incoming.next() }
        AsyncFunction("resolveShare") Coroutine { id: String, generation: String?, bot: String?, original: Boolean ->
            deviceOperation {
                val share = Incoming.claimShare(id)
                try {
                    if (generation != null) host.withSession(generation) { session ->
                        media.sendShare(session, share, bot, original)
                    }
                } finally {
                    share.fileIds.forEach(media::release)
                }
                Unit
            }
        }
        AsyncFunction("preference") { key: String, value: String ->
            val valid = when (key) {
                "appearance" -> value in listOf("light", "dark", "system")
                "language" -> value in listOf("en", "zh-Hans", "system")
                "voiceInput" -> value in listOf("audio_message", "dictation")
                else -> false
            }
            if (!valid) throw HostFailure("unavailable")
            preferences.edit().putString(key, value).apply()
            if (key == "language") notifications.refresh()
            if (key != "voiceInput") ProgressSurfaces.refresh(application)
        }
        AsyncFunction("previewPairing") Coroutine { source: String, entry: String? ->
            deviceOperation {
                if (source == "scan") permission(Manifest.permission.CAMERA)
                input.preview(source, entry)
            }
        }
        AsyncFunction("resolvePairing") Coroutine { id: String, accept: Boolean ->
            deviceOperation {
                val invitation = input.takeInvitation(id)
                if (accept) {
                    speech.suspendAudio()
                    bots.clear()
                    host.redeem(invitation)
                }
            }
        }
        AsyncFunction("activate") Coroutine { instance: String ->
            deviceOperation {
                speech.suspendAudio()
                bots.clear()
                host.withPairing(instance) { runtime, pairing -> runtime.activate(pairing).close() }
            }
        }
        AsyncFunction("removePairing") Coroutine { instance: String ->
            deviceOperation {
                speech.suspendAudio()
                bots.clear()
                host.withPairing(instance) { runtime, pairing -> runtime.removePairing(pairing) }
                notifications.forget(instance)
            }
        }
        AsyncFunction("abandonBlockedOutbox") Coroutine { instance: String, expectedCount: Int ->
            deviceOperation {
                if (expectedCount <= 0) throw HostFailure("stale_operation")
                host.withPairing(instance) { runtime, pairing ->
                    runtime.abandonBlockedOutbox(pairing, expectedCount.toULong())
                }
            }
        }
        AsyncFunction("notificationSettings") Coroutine { generation: String ->
            deviceOperation { notifications.settings(generation) }
        }
        AsyncFunction("enableNotifications") Coroutine { generation: String, namespace: String, distributor: String? ->
            deviceOperation {
                if (android.os.Build.VERSION.SDK_INT >= 33) permission(Manifest.permission.POST_NOTIFICATIONS)
                notifications.enable(generation, namespace, distributor)
            }
        }
        AsyncFunction("disableNotifications") Coroutine { generation: String ->
            deviceOperation { notifications.disable(generation) }
        }
        AsyncFunction("updateNotificationPreferences") Coroutine { generation: String, preferences: String ->
            deviceOperation { host.withSession(generation) { it.updateNotificationPreferences(preferences) } }
        }
        AsyncFunction("pinProgress") Coroutine { generation: String, bot: String?, expected: String? ->
            deviceOperation {
                if (android.os.Build.VERSION.SDK_INT >= 33) {
                    try { permission(Manifest.permission.POST_NOTIFICATIONS) }
                    catch (failure: HostFailure) {
                        if (failure.code != "permission_required") throw failure
                        // A denied notification permission still allows the launcher widget.
                    }
                }
                host.withSession(generation) { it.pinProgress(bot, expected) }
                ProgressSurfaces.notificationsEnabled(application)
            }
        }
        AsyncFunction("unpinProgress") Coroutine { reference: String ->
            deviceOperation { host.current().unpinProgress(reference) }
        }
        AsyncFunction("resolveDestination") Coroutine { id: String, open: Boolean ->
            deviceOperation {
                val entry = Incoming.claimConversation(id)
                if (!open) return@deviceOperation null
                if (!host.isForeground()) throw HostFailure("operation_cancelled")
                when (entry) {
                    is ConversationEntry.Notification -> notifications.resolve(entry.hint)
                    is ConversationEntry.Progress -> host.current().openProgress(entry.reference)
                }
            }
        }
        AsyncFunction("mediaCacheBytes") Coroutine { instance: String ->
            deviceOperation { host.current().mediaCacheBytes(instance).toDouble() }
        }
        AsyncFunction("clearMediaCache") Coroutine { instance: String ->
            deviceOperation { host.current().clearMediaCache(instance) }
        }
        AsyncFunction("openDraft") Coroutine { instance: String, bot: String? ->
            deviceOperation {
                val draft = host.current().openComposition(instance, bot)
                mapOf(
                    "revision" to draft.revision,
                    "text" to draft.content.text,
                    "replyTo" to draft.replyTo,
                    "awaitingReceipt" to draft.awaitingReceipt,
                )
            }
        }
        AsyncFunction("saveDraft") Coroutine { instance: String, bot: String?, revision: String, text: String, replyTo: String? ->
            deviceOperation { host.current().saveComposition(instance, bot, revision, text, replyTo) }
        }
        AsyncFunction("screenAction") Coroutine { generation: String, request: String ->
            deviceOperation { host.withSession(generation) { it.screenAction(request) } }
        }
        AsyncFunction("bot") Coroutine { generation: String, bot: String, command: String, argument: String ->
            deviceOperation { host.withSession(generation) { bots.command(it, bot, command, argument) } }
        }
        AsyncFunction("pick") Coroutine { source: String ->
            deviceOperation {
                if (source == "camera") permission(Manifest.permission.CAMERA)
                input.pick(source)
            }
        }
        Function("releaseFile") { id: String -> media.release(id) }
        AsyncFunction("openFile") Coroutine { generation: String, kind: String, id: String, mime: String, name: String ->
            deviceOperation { host.withSession(generation) { media.open(it, kind, id, mime, name) } }
        }
        AsyncFunction("submit") Coroutine { generation: String, bot: String?, revision: String, files: List<String>, original: Boolean ->
            deviceOperation {
                host.withSession(generation) { session ->
                    val staged = media.stage(files, revision, original)
                    if (bot == null) {
                        session.enqueueComposition(revision, staged)
                    } else {
                        val thread = bots.thread(generation, bot)
                        thread.sendComposition(revision, media.upload(thread, staged))
                    }
                    Unit
                }
            }
        }
        AsyncFunction("requestMicrophonePermission") Coroutine { ->
            deviceOperation {
                permission(Manifest.permission.RECORD_AUDIO)
                host.refreshPermissions()
            }
        }
        Function("updateRecordingIntent") { id: String, active: Boolean -> speech.recordingIntent.update(id, active) }
        AsyncFunction("voice") Coroutine { generation: String, command: String, argument: String ->
            deviceOperation {
                if (command in setOf("hands_free", "dictation", "audio_message", "unmute"))
                    permission(Manifest.permission.RECORD_AUDIO)
                speech.command(generation, command, argument)
            }
        }
        AsyncFunction("speechTarget") Coroutine { generation: String ->
            deviceOperation { host.withSession(generation) { speech.preferred(it) } }
        }
        AsyncFunction("selectSpeech") Coroutine { generation: String, namespace: String? ->
            deviceOperation { host.withSession(generation) { speech.select(it, namespace) } }
        }
        AsyncFunction("previewVoice") Coroutine { generation: String, namespace: String, voice: String, chinese: Boolean ->
            deviceOperation { speech.preview(generation, namespace, voice, chinese) }
        }
        AsyncFunction("copyText") Coroutine { text: String ->
            withContext(Dispatchers.Main) {
                application.getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText("Roamie", text))
                Unit
            }
        }
        AsyncFunction("shareDiagnostics") Coroutine { generation: String ->
            deviceOperation {
                host.withSession(generation) { session ->
                    val view = session.snapshot()
                    val report = "Roamie\nAndroid " + android.os.Build.VERSION.SDK_INT +
                        "\nData " + view.environment.data.name + "\nSignal " + view.environment.signal.name +
                        "\nOutbox " + view.chat.outbox.size
                    val share = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, report)
                    application.startActivity(Intent.createChooser(share, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }
            }
        }
        Function("openSettings") {
            application.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:" + application.packageName)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }
    }
}
