package com.camlink.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Binder
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import android.view.Surface
import androidx.core.app.NotificationCompat
import uniffi.camlink_mobile_core.CamLinkCallbacks
import uniffi.camlink_mobile_core.CamLinkClient
import uniffi.camlink_mobile_core.MobileVideoProfile

class StreamService : Service(), CamLinkCallbacks {
    inner class LocalBinder : Binder() {
        fun service(): StreamService = this@StreamService
    }

    private val binder = LocalBinder()
    private lateinit var encoder: CameraEncoder
    private lateinit var client: CamLinkClient
    private var wakeLock: PowerManager.WakeLock? = null

    @Volatile
    var statusText: String = "Idle"
        private set

    @Volatile
    var isConnected: Boolean = false
        private set

    @Volatile
    private var isConnecting: Boolean = false

    var onStatusChanged: ((connected: Boolean, text: String) -> Unit)? = null

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        encoder = CameraEncoder(this) { h264 ->
            if (isConnected && !client.sendH264(h264)) {
                Log.w("CamLink", "Dropped H264 frame (send queue full)")
            }
        }
        client = CamLinkClient(this)
    }

    override fun onBind(intent: Intent?): IBinder = binder

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val notification = buildNotification("CamLink ready")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(1, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA)
        } else {
            startForeground(1, notification)
        }
        return START_NOT_STICKY
    }

    fun setPreviewSurface(surface: Surface?) {
        encoder.setPreviewSurface(surface)
    }

    fun startPreviewOnly() {
        encoder.start()
    }

    fun connect(lanHost: String, tryUsbFirst: Boolean) {
        if (isConnecting) return
        isConnecting = true
        acquireWakeLock()
        updateStatus(false, "Connecting...")
        val deviceName = "${Build.MANUFACTURER} ${Build.MODEL}"
        encoder.getSupportedProfilesAsync { profiles ->
            if (!isConnecting) return@getSupportedProfilesAsync
            client.connect(lanHost, tryUsbFirst, deviceName, profiles)
        }
    }

    fun disconnect() {
        isConnecting = false
        client.disconnect()
        if (encoder.hasPreviewSurface) {
            encoder.ensurePreviewRunning()
        } else {
            encoder.stop()
        }
        releaseWakeLock()
        updateStatus(false, "Disconnected")
        stopForeground(STOP_FOREGROUND_REMOVE)
    }

    fun switchCamera() {
        encoder.switchCamera()
    }

    override fun onConnected(transport: String) {
        isConnecting = false
        updateStatus(true, "LIVE • $transport")
        updateNotification("Streaming over $transport")
    }

    override fun onDisconnected(reason: String) {
        isConnecting = false
        if (encoder.hasPreviewSurface) {
            encoder.ensurePreviewRunning()
        } else {
            encoder.stop()
        }
        releaseWakeLock()
        updateStatus(false, reason)
        stopForeground(STOP_FOREGROUND_REMOVE)
    }

    override fun onSetConfig(profile: MobileVideoProfile) {
        encoder.start(profile)
    }

    override fun onSetBitrate(bitrateKbps: UInt) {
        encoder.updateBitrate(bitrateKbps.toInt())
    }

    override fun onSwitchCamera() {
        encoder.switchCamera()
    }

    override fun onRequestKeyframe() {
        encoder.requestKeyframe()
    }

    override fun onDestroy() {
        disconnect()
        encoder.release()
        client.close()
        super.onDestroy()
    }

    private fun updateStatus(connected: Boolean, text: String) {
        isConnected = connected
        statusText = text
        onStatusChanged?.invoke(connected, text)
    }

    private fun acquireWakeLock() {
        if (wakeLock == null) {
            val pm = getSystemService(POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "CamLink::StreamLock")
        }
        if (wakeLock?.isHeld == false) {
            wakeLock?.acquire(4 * 60 * 60 * 1000L)
        }
    }

    private fun releaseWakeLock() {
        if (wakeLock?.isHeld == true) {
            wakeLock?.release()
        }
    }

    private fun createNotificationChannel() {
        val mgr = getSystemService(NotificationManager::class.java)
        val ch = NotificationChannel("camlink", "CamLink Stream", NotificationManager.IMPORTANCE_LOW)
        mgr.createNotificationChannel(ch)
    }

    private fun buildNotification(text: String): Notification {
        return NotificationCompat.Builder(this, "camlink")
            .setContentTitle("CamLink")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.presence_video_online)
            .setOngoing(true)
            .build()
    }

    private fun updateNotification(text: String) {
        val mgr = getSystemService(NotificationManager::class.java)
        mgr.notify(1, buildNotification(text))
    }
}