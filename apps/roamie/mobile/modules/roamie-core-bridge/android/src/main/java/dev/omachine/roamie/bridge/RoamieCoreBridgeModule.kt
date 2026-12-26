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
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.HapticFeedbackConstants
import androidx.activity.ComponentActivity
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
        ?: throw HostFailure(HostFailureCode.UNAVAILABLE)
    private val preferences get() = application.devicePreferences
    private val media get() = Incoming.files(application)
    private lateinit var input: DeviceInput
    private val bots = BotFocus { update -> emit("process", update) }
    private lateinit var host: RuntimeHost
    private lateinit var location: PhoneLocation
    private lateinit var speech: VoiceCoordinator
    private lateinit var notifications: NotificationCoordinator

    private val window = WindowPresence { state ->
        if (!closed) {
            if (state != ApplicationState.FOREGROUND) speech.suspendAudio()
            host.transition(state)
            Incoming.observe(if (state == ApplicationState.FOREGROUND) ::signalEntry else null)
        }
    }

    private fun signalEntry() = emit("entry", emptyMap<String, Any>())

    private fun observeWindow() {
        (appContext.currentActivity as? ComponentActivity)?.let(window::attach)
    }

    private suspend fun requirePermission(name: String, waitForLaunch: Boolean = false) = withContext(Dispatchers.Main) {
        window.guardPermissionRequest(waitForLaunch) {
            if (application.checkSelfPermission(name) == PackageManager.PERMISSION_GRANTED)
                return@guardPermissionRequest
            val manager = appContext.permissions ?: throw HostFailure(HostFailureCode.PERMISSION_REQUIRED)
            suspendCancellableCoroutine { continuation ->
                manager.askForPermissions({ if (continuation.isActive) continuation.resume(Unit) }, name)
            }
        }
        // A dismissed dialog can return a denial after Home. Classify the window
        // transition first, so only a real denial offers system settings.
        if (application.checkSelfPermission(name) != PackageManager.PERMISSION_GRANTED) {
            throw HostFailure(HostFailureCode.PERMISSION_REQUIRED)
        }
    }

    override fun definition() = ModuleDefinition {
        Name("RoamieCoreBridge")
        Events("changed", "entry", "process", "audio", "notifications")

        View(NativePhotoView::class) {
            Events("onPhotoLoad")
            Prop("source") { view: NativePhotoView, source: Map<String, String>? ->
                val generation = source?.get("generation")
                val id = source?.get("id")
                val kind = source?.get("kind")
                val rendition = source?.get("rendition")
                val thumbnailPolicy = source?.get("thumbnailPolicy")
                val mime = source?.get("mime")
                val name = source?.get("name")
                if (generation == null || id == null || kind == null) {
                    view.bind()
                } else if ((rendition == "viewer" || rendition == "original") && mime != null && name != null) {
                    view.bind(source) {
                        host.withSession(generation) { session ->
                            val preview = if (kind == "blob" && rendition == "viewer") {
                                withMediaCancellation { token -> session.viewerPhotoPreview(id, token) }
                            } else null
                            if (preview != null) {
                                BitmapFactory.decodeByteArray(preview, 0, preview.size)
                            } else {
                                media.decodeOriginal(session, kind, id, mime, name)
                            }
                        }
                    }
                } else if (rendition == "thumbnail") {
                    view.bind(source) {
                        host.withSession(generation) { session ->
                            when (kind) {
                                "local" -> media.thumbnail(id)
                                "blob" -> when (thumbnailPolicy) {
                                    "allowOriginal" -> withMediaCancellation { token -> session.visiblePhotoThumbnail(id, token) }
                                    "derived" -> withMediaCancellation { token -> session.derivedPhotoThumbnail(id, token) }
                                    else -> session.cachedPhotoThumbnail(id)
                                }
                                else -> null
                            }?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
                        }
                    }
                } else {
                    view.bind()
                }
            }
            OnViewDestroys { view: NativePhotoView -> view.bind() }
        }

        View(OverlaySurface::class) {
            Name("OverlaySurface")
            Prop("covered") { view: OverlaySurface, covered: Boolean -> view.setCovered(covered) }
        }

        OnCreate {
            input = DeviceInput(media) { appContext.currentActivity ?: throw HostFailure(HostFailureCode.UNAVAILABLE) }
            speech = VoiceCoordinator(application, { host }) { emit("audio", it) }
            location = PhoneLocation(application, window) { appContext.permissions }
            host = RuntimeHost(application, speech, location) { emit("changed", emptyMap<String, Any>()) }
            notifications = NotificationCoordinator(application, host) { emit("notifications", emptyMap<String, Any>()) }
            NotificationReceiver.coordinator = notifications
            host.onConnected = { notifications.refresh() }
            host.onForeground = { media.sweepTemporary() }
        }
        OnDestroy {
            closed = true
            main.post { window.detach() }
            Incoming.observe(null)
            if (::notifications.isInitialized && NotificationReceiver.coordinator === notifications) {
                NotificationReceiver.coordinator = null
            }
            if (::input.isInitialized) input.close()
            val botsJob = bots.shutdown()
            if (::host.isInitialized) {
                host.onConnected = null
                host.onForeground = null
                val notificationsRef = if (::notifications.isInitialized) notifications else null
                val speechRef = if (::speech.isInitialized) speech else null
                host.shutdown {
                    notificationsRef?.shutdown()
                    speechRef?.shutdown()
                    botsJob.join()
                }
            }
        }
        OnActivityEntersForeground { main.post { if (!closed) observeWindow() } }
        OnActivityResult { _, payload -> input.onResult(payload) }

        AsyncFunction("initialize") Coroutine { ->
            deviceOperation {
                withContext(Dispatchers.Main.immediate) {
                    application.syncLaunchAppearance()
                    observeWindow()
                }
                host.initialize()
                mapOf("appearance" to preferences.getString("appearance", "system"),
                    "language" to preferences.getString("language", "system"),
                    "voiceInput" to preferences.getString("voiceInput", "dictation"))
            }
        }
        AsyncFunction("readHome") Coroutine { -> deviceOperation { host.withRuntime { it.homeView() } } }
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
            if (!valid) throw HostFailure(HostFailureCode.UNAVAILABLE)
            preferences.edit().putString(key, value).apply()
            if (key == "appearance") application.syncLaunchAppearance()
            if (key == "language") notifications.refresh()
            if (key != "voiceInput") ProgressSurfaces.refresh(application)
        }
        AsyncFunction("previewPairing") Coroutine { source: String, entry: String? ->
            deviceOperation {
                if (source == "scan") requirePermission(Manifest.permission.CAMERA)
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
                media.sweepTemporary()
                notifications.forget(instance)
            }
        }
        AsyncFunction("abandonBlockedOutbox") Coroutine { instance: String, expectedCount: Int ->
            deviceOperation {
                if (expectedCount <= 0) throw HostFailure(HostFailureCode.STALE_OPERATION)
                host.withPairing(instance) { runtime, pairing ->
                    runtime.abandonBlockedOutbox(pairing, expectedCount.toULong())
                }
            }
        }
        AsyncFunction("requestInitialNotifications") Coroutine { ->
            deviceOperation {
                notifications.requestInitialPermission {
                    if (android.os.Build.VERSION.SDK_INT >= 33) {
                        requirePermission(Manifest.permission.POST_NOTIFICATIONS, waitForLaunch = true)
                    }
                }
            }
        }
        AsyncFunction("deferNotifications") Coroutine { generation: String ->
            deviceOperation { notifications.deferReminder(generation) }
        }
        AsyncFunction("notificationSettings") Coroutine { generation: String ->
            deviceOperation { notifications.settings(generation) }
        }
        AsyncFunction("enableNotifications") Coroutine { generation: String, namespace: String, distributor: String? ->
            deviceOperation {
                if (android.os.Build.VERSION.SDK_INT >= 33) {
                    try { requirePermission(Manifest.permission.POST_NOTIFICATIONS) }
                    catch (failure: HostFailure) {
                        if (failure.code == "permission_required") notifications.recordPermissionDenial()
                        throw failure
                    }
                }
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
                    try { requirePermission(Manifest.permission.POST_NOTIFICATIONS) }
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
            deviceOperation { host.withRuntime { it.unpinProgress(reference) } }
        }
        AsyncFunction("resolveDestination") Coroutine { id: String, open: Boolean ->
            deviceOperation {
                val entry = Incoming.claimConversation(id)
                if (!open) return@deviceOperation null
                if (!host.isForeground()) throw HostFailure(HostFailureCode.CANCELLED)
                when (entry) {
                    is ConversationEntry.Notification -> notifications.resolve(entry.hint)
                    is ConversationEntry.Progress -> host.withRuntime { it.openProgress(entry.reference) }
                }
            }
        }
        AsyncFunction("mediaCacheBytes") Coroutine { instance: String ->
            deviceOperation { host.withRuntime { it.mediaCacheBytes(instance).toDouble() } }
        }
        AsyncFunction("clearMediaCache") Coroutine { instance: String ->
            deviceOperation {
                host.withRuntime { it.clearMediaCache(instance) }
                media.sweepTemporary()
            }
        }
        AsyncFunction("openDraft") Coroutine { instance: String, bot: String? ->
            deviceOperation {
                val draft = host.withRuntime { it.openComposition(instance, bot) }
                mapOf(
                    "revision" to draft.revision,
                    "text" to draft.content.text,
                    "replyTo" to draft.replyTo,
                    "awaitingReceipt" to draft.awaitingReceipt,
                )
            }
        }
        AsyncFunction("saveDraft") Coroutine { instance: String, bot: String?, revision: String, text: String, replyTo: String? ->
            deviceOperation { host.withRuntime { it.saveComposition(instance, bot, revision, text, replyTo) } }
        }
        AsyncFunction("screenAction") Coroutine { generation: String, request: String ->
            deviceOperation { host.withSession(generation) { it.screenAction(request) } }
        }
        AsyncFunction("bot") Coroutine { generation: String, bot: String, command: String, argument: String ->
            deviceOperation { host.withSession(generation) { bots.command(it, bot, command, argument) } }
        }
        AsyncFunction("pick") Coroutine { source: String ->
            deviceOperation {
                if (source == "camera") requirePermission(Manifest.permission.CAMERA)
                input.pick(source)
            }
        }
        Function("releaseFile") { id: String -> media.release(id) }
        AsyncFunction("openFile") Coroutine { generation: String, kind: String, id: String, mime: String, name: String ->
            deviceOperation { host.withSession(generation) { media.open(it, kind, id, mime, name) } }
        }
        AsyncFunction("exportFile") Coroutine { generation: String, kind: String, id: String, mime: String, name: String, action: String ->
            deviceOperation {
                var temporary: OriginalFile? = null
                try {
                    val (owner, attachment) = host.withSession(generation) {
                        val instance = it.pairingInstanceId()
                        val file = media.original(it, kind, id, mime, name, requireImage = action == "copy")
                        temporary = file
                        instance to file
                    }
                    val label = exportLabel(name, attachment.file.extension)
                    when (action) {
                        "copy", "share" -> {
                            val uri = media.uri(attachment.file, label)
                            if (action == "copy") attachment.copy(application, uri)
                            else attachment.share(application, uri)
                            // External readers use the same expiring directory as a file viewer.
                            temporary = null
                            media.releaseOriginal(attachment.file, delete = false)
                        }
                        "save" -> {
                            val destination = input.saveDocument(attachment.mime, label)
                            if (destination != null) {
                                host.requireExportOwner(owner)
                                attachment.save(application, destination)
                            }
                        }
                        else -> throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
                    }
                } finally { temporary?.let { media.releaseOriginal(it.file, delete = true) } }
            }
        }
        AsyncFunction("submit") Coroutine { generation: String, bot: String?, revision: String, files: List<String>, references: String ->
            deviceOperation {
                host.withSession(generation) { session ->
                    val staged = media.stage(files, revision)
                    if (bot == null) {
                        session.enqueueComposition(revision, staged, references)
                    } else {
                        if (references != "[]") throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
                        session.sendBotComposition(bot, revision, media.upload(session, staged))
                    }
                    Unit
                }
            }
        }
        AsyncFunction("locationPermission") Coroutine { ->
            deviceOperation { location.permission().name.lowercase() }
        }
        AsyncFunction("requestMicrophonePermission") Coroutine { ->
            deviceOperation {
                requirePermission(Manifest.permission.RECORD_AUDIO)
                host.refreshPermissions()
            }
        }
        Function("touchFeedback") { kind: String ->
            main.post {
                val view = appContext.currentActivity?.window?.decorView
                if (!closed && view?.hasWindowFocus() == true) {
                    // The platform respects the user's touch feedback setting.
                    val effect = when (kind) {
                        "hold" -> HapticFeedbackConstants.LONG_PRESS
                        "threshold" -> HapticFeedbackConstants.VIRTUAL_KEY
                        else -> return@post
                    }
                    view.performHapticFeedback(effect)
                }
            }
            Unit
        }
        Function("updateRecordingIntent") { id: String, active: Boolean -> speech.recordingIntent.update(id, active) }
        AsyncFunction("voice") Coroutine { generation: String, command: String, argument: String ->
            deviceOperation {
                speech.command(generation, command, argument) {
                    requirePermission(Manifest.permission.RECORD_AUDIO)
                }
            }
        }
        AsyncFunction("speechTarget") Coroutine { generation: String ->
            deviceOperation { host.withSession(generation) { speech.preferredSpeech(it) } }
        }
        AsyncFunction("selectSpeech") Coroutine { generation: String, namespace: String? ->
            deviceOperation { host.withSession(generation) { speech.selectSpeech(it, namespace) } }
        }
        AsyncFunction("previewVoice") Coroutine {
                generation: String, owner: String, namespace: String, voice: String, chinese: Boolean,
                revision: String, synthesisSpeed: Double? ->
            deviceOperation { speech.preview(generation, owner, namespace, voice, chinese, revision, synthesisSpeed) }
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
                    val voiceTrace = speech.diagnostics?.summary(session.pairingInstanceId()).orEmpty()
                    val report = "Roamie\nAndroid ${android.os.Build.VERSION.RELEASE} (API ${android.os.Build.VERSION.SDK_INT})" +
                        "\nData " + view.environment.data.name.lowercase() + "\nSignal " + view.environment.signal.name.lowercase() +
                        "\nOutbox " + view.chat.outbox.size + voiceTrace
                    val share = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, report)
                    application.startActivity(Intent.createChooser(share, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }
            }
        }
        Function("openSettings") { openAppSettings() }
        Function("openNotificationSettings") {
            val app = application
            runCatching { app.startActivity(DeviceAlerts(app).settingsIntent()) }.getOrElse { openAppSettings() }
        }
    }

    private fun openAppSettings() {
        application.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.parse("package:" + application.packageName)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}
