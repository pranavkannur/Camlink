package com.camlink.app

import android.Manifest
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import kotlin.concurrent.thread

class MainActivity : AppCompatActivity() {
    private var service: StreamService? = null
    private var bound = false

    private lateinit var statusView: TextView
    private lateinit var discoveryView: TextView
    private lateinit var hostInput: EditText
    private lateinit var connectBtn: Button
    private lateinit var dimOverlay: View
    private lateinit var textureView: TextureView
    private var previewSurface: Surface? = null

    @Volatile
    private var discoveryRunning = false
    private var discoveryThread: Thread? = null
    private var discoverySocket: DatagramSocket? = null
    private var discoveredHostIp: String? = null

    private val permLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { granted ->
        if (granted[Manifest.permission.CAMERA] == true) {
            service?.startPreviewOnly()
        }
    }

    private val qrLauncher = registerForActivityResult(ScanContract()) { result ->
        val raw = result.contents?.trim() ?: return@registerForActivityResult
        val parsedHost = Uri.parse(raw).host?.takeIf { it.isNotBlank() }
            ?: raw.takeIf { it.contains('.') && !it.contains(' ') }
        if (!parsedHost.isNullOrBlank()) {
            hostInput.setText(parsedHost)
            saveLastHost(parsedHost)
            startAndConnect(parsedHost, tryUsbFirst = false)
        }
    }

    private val conn = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
            val svc = (binder as StreamService.LocalBinder).service()
            service = svc
            bound = true
            svc.onStatusChanged = { connected, text ->
                runOnUiThread { refreshStatus(connected, text) }
            }
            if (previewSurface?.isValid == true) {
                svc.setPreviewSurface(previewSurface)
            }
            refreshStatus(svc.isConnected, svc.statusText)
            if (hasCameraPerm()) svc.startPreviewOnly()
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            bound = false
            service = null
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        supportActionBar?.hide()
        setContentView(buildUi())
        loadLastHost()?.let { hostInput.setText(it) }
        requestPermsIfNeeded()
        bindService(Intent(this, StreamService::class.java), conn, Context.BIND_AUTO_CREATE)
    }

    override fun onResume() {
        super.onResume()
        startDiscovery()
    }

    override fun onPause() {
        stopDiscovery()
        super.onPause()
    }

    override fun onDestroy() {
        stopDiscovery()
        if (bound) {
            service?.onStatusChanged = null
            unbindService(conn)
            bound = false
        }
        super.onDestroy()
    }

    private fun startAndConnect(host: String, tryUsbFirst: Boolean = true) {
        if (!hasCameraPerm()) {
            requestPermsIfNeeded()
            return
        }
        val trimmed = host.trim()
        if (trimmed.isNotEmpty()) {
            saveLastHost(trimmed)
        }
        ContextCompat.startForegroundService(this, Intent(this, StreamService::class.java))
        service?.connect(lanHost = trimmed, tryUsbFirst = tryUsbFirst)
    }

    private fun saveLastHost(host: String) {
        getSharedPreferences("camlink_prefs", Context.MODE_PRIVATE)
            .edit()
            .putString("last_host", host)
            .apply()
    }

    private fun loadLastHost(): String? {
        return getSharedPreferences("camlink_prefs", Context.MODE_PRIVATE)
            .getString("last_host", null)
            ?.takeIf { it.isNotBlank() }
    }

    private fun startDiscovery() {
        if (discoveryRunning) return
        discoveryRunning = true
        discoveryThread = thread(name = "CamLinkDiscovery") {
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val lock = runCatching {
                wifi?.createMulticastLock("CamLinkDiscovery")?.apply {
                    setReferenceCounted(false)
                    acquire()
                }
            }.getOrNull()
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(7880))
                    soTimeout = 1000
                }
                discoverySocket = sock
                val buf = ByteArray(1024)
                val pkt = DatagramPacket(buf, buf.size)
                while (discoveryRunning) {
                    try {
                        sock.receive(pkt)
                        val senderIp = pkt.address?.hostAddress ?: continue
                        val raw = String(pkt.data, pkt.offset, pkt.length, Charsets.UTF_8)
                        val json = runCatching { JSONObject(raw) }.getOrNull() ?: continue
                        if (json.optString("service") != "camlink") continue
                        val pcName = json.optString("host_name", "PC").ifBlank { "PC" }
                        runOnUiThread {
                            discoveredHostIp = senderIp
                            discoveryView.text = "Found on Wi-Fi: $pcName ($senderIp) — Tap to use"
                            discoveryView.visibility = View.VISIBLE
                            if (hostInput.text.isNullOrBlank()) {
                                hostInput.setText(senderIp)
                            }
                        }
                    } catch (_: SocketTimeoutException) {
                        // Continue polling while discoveryRunning
                    }
                }
            } catch (_: Exception) {
                // Socket closed on stopDiscovery or bind unavailable
            } finally {
                runCatching { discoverySocket?.close() }
                discoverySocket = null
                runCatching {
                    if (lock?.isHeld == true) lock.release()
                }
            }
        }
    }

    private fun stopDiscovery() {
        discoveryRunning = false
        runCatching { discoverySocket?.close() }
        discoverySocket = null
        discoveryThread?.interrupt()
        discoveryThread = null
    }

    private fun refreshStatus(connected: Boolean, text: String) {
        statusView.text = text
        statusView.setTextColor(Color.parseColor(if (connected) "#10B981" else "#F59E0B"))
        connectBtn.text = if (connected) "Disconnect" else "Connect (USB / Wi-Fi)"
        connectBtn.setBackgroundColor(Color.parseColor(if (connected) "#22242C" else "#10B981"))
        connectBtn.setTextColor(Color.parseColor(if (connected) "#E5E7EB" else "#090A0F"))
    }

    private fun hasCameraPerm(): Boolean {
        return ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED
    }

    private fun requestPermsIfNeeded() {
        val perms = mutableListOf(Manifest.permission.CAMERA)
        if (Build.VERSION.SDK_INT >= 33) perms.add(Manifest.permission.POST_NOTIFICATIONS)
        val missing = perms.filter {
            ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
        }
        if (missing.isNotEmpty()) permLauncher.launch(missing.toTypedArray())
    }

    private fun setDimMode(dim: Boolean) {
        dimOverlay.visibility = if (dim) View.VISIBLE else View.GONE
        window.attributes = window.attributes.apply {
            screenBrightness = if (dim) 0.01f else -1f
        }
    }

    private fun buildUi(): View {
        val root = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#090A0F"))
        }

        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(36, 48, 36, 36)
        }

        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val title = TextView(this).apply {
            text = "CamLink"
            textSize = 20f
            setTypeface(null, Typeface.BOLD)
            setTextColor(Color.parseColor("#E5E7EB"))
        }
        statusView = TextView(this).apply {
            text = "Idle"
            textSize = 12f
            typeface = Typeface.MONOSPACE
            setTextColor(Color.parseColor("#F59E0B"))
            gravity = Gravity.END
        }
        header.addView(title, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
        header.addView(statusView)
        col.addView(header)

        textureView = TextureView(this).apply {
            surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                override fun onSurfaceTextureAvailable(st: SurfaceTexture, w: Int, h: Int) {
                    st.setDefaultBufferSize(1920, 1080)
                    val s = Surface(st)
                    previewSurface = s
                    service?.setPreviewSurface(s)
                }

                override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, w: Int, h: Int) {
                    st.setDefaultBufferSize(1920, 1080)
                }

                override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                    service?.setPreviewSurface(null)
                    previewSurface?.release()
                    previewSurface = null
                    return true
                }

                override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
            }
        }
        val previewLp = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f).apply {
            topMargin = 24
            bottomMargin = 24
        }
        col.addView(textureView, previewLp)

        discoveryView = TextView(this).apply {
            visibility = View.GONE
            textSize = 11f
            typeface = Typeface.MONOSPACE
            setTextColor(Color.parseColor("#06B6D4"))
            setBackgroundColor(Color.parseColor("#111622"))
            setPadding(24, 14, 24, 14)
            setOnClickListener {
                discoveredHostIp?.let { ip ->
                    hostInput.setText(ip)
                    saveLastHost(ip)
                    startAndConnect(ip, tryUsbFirst = false)
                }
            }
        }
        val discLp = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { bottomMargin = 10 }
        col.addView(discoveryView, discLp)

        hostInput = EditText(this).apply {
            hint = "PC Wi-Fi IP (optional if using USB)"
            setHintTextColor(Color.parseColor("#9CA3AF"))
            setTextColor(Color.parseColor("#E5E7EB"))
            setBackgroundColor(Color.parseColor("#16171D"))
            typeface = Typeface.MONOSPACE
            setPadding(24, 20, 24, 20)
        }
        col.addView(hostInput)

        connectBtn = Button(this).apply {
            text = "Connect (USB / Wi-Fi)"
            setBackgroundColor(Color.parseColor("#10B981"))
            setTextColor(Color.parseColor("#090A0F"))
            typeface = Typeface.MONOSPACE
            setOnClickListener {
                if (service?.isConnected == true) {
                    service?.disconnect()
                } else {
                    startAndConnect(hostInput.text.toString())
                }
            }
        }
        val btnLp = LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.MATCH_PARENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ).apply { topMargin = 16 }
        col.addView(connectBtn, btnLp)

        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
        }
        fun smallBtn(label: String, textColor: String, onClick: () -> Unit): Button {
            return Button(this).apply {
                text = label
                setBackgroundColor(Color.parseColor("#16171D"))
                setTextColor(Color.parseColor(textColor))
                typeface = Typeface.MONOSPACE
                setOnClickListener { onClick() }
            }
        }
        val lpHalf = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
            topMargin = 12
            marginEnd = 8
        }
        val lpLast = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
            topMargin = 12
        }

        row.addView(smallBtn("Scan QR", "#06B6D4") {
            qrLauncher.launch(ScanOptions().setPrompt("Scan CamLink Desktop QR"))
        }, lpHalf)
        row.addView(smallBtn("Flip", "#E5E7EB") { service?.switchCamera() }, lpHalf)
        row.addView(smallBtn("Dim", "#F59E0B") { setDimMode(true) }, lpLast)
        col.addView(row)

        root.addView(col)

        dimOverlay = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            visibility = View.GONE
            setOnClickListener { setDimMode(false) }
            addView(TextView(this@MainActivity).apply {
                text = "Power Saver Active — Tap to Wake"
                setTextColor(Color.parseColor("#4B5563"))
                typeface = Typeface.MONOSPACE
                gravity = Gravity.CENTER
            })
        }
        root.addView(dimOverlay)
        return root
    }
}