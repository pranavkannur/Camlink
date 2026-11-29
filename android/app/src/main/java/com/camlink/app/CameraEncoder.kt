package com.camlink.app

import android.annotation.SuppressLint
import android.content.Context
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Range
import android.util.Size
import android.view.Surface
import uniffi.camlink_mobile_core.MobileVideoProfile
import java.util.concurrent.Executor
import kotlin.math.abs

class CameraEncoder(
    context: Context,
    private val onEncodedH264: (ByteArray) -> Unit,
) {
    private val cameraManager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private val thread = HandlerThread("CamLinkEncoder").apply { start() }
    private val handler = Handler(thread.looper)

    // All camera/codec fields are touched exclusively on `handler`
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var codec: MediaCodec? = null
    private var encoderSurface: Surface? = null
    private var previewSurface: Surface? = null

    private var isRunning = false
    private var useFrontCamera = false
    private var currentProfile = MobileVideoProfile(1920u, 1080u, 30u, 10000u)
    private var spsPps: ByteArray? = null

    @Volatile
    var hasPreviewSurface: Boolean = false
        private set

    private var cachedProfiles: List<MobileVideoProfile>? = null

    private var encFrames = 0
    private var encBytes = 0
    private var lastStatsMs = 0L

    init {
        handler.post {
            cachedProfiles = computeSupportedProfiles()
        }
    }

    fun getSupportedProfilesAsync(onReady: (List<MobileVideoProfile>) -> Unit) {
        handler.post {
            val profiles = cachedProfiles ?: computeSupportedProfiles().also { cachedProfiles = it }
            onReady(profiles)
        }
    }

    fun supportedProfiles(): List<MobileVideoProfile> {
        return cachedProfiles ?: computeSupportedProfiles().also { cachedProfiles = it }
    }

    private fun computeSupportedProfiles(): List<MobileVideoProfile> {
        val candidates = listOf(
            MobileVideoProfile(1920u, 1080u, 60u, 15000u),
            MobileVideoProfile(1920u, 1080u, 30u, 10000u),
            MobileVideoProfile(1280u, 720u, 60u, 9000u),
            MobileVideoProfile(1280u, 720u, 30u, 5000u),
        )
        val camId = pickCameraId() ?: return candidates
        val chars = cameraManager.getCameraCharacteristics(camId)
        val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        val sizes = map?.getOutputSizes(MediaCodec::class.java)?.toSet() ?: emptySet()
        val fpsRanges = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES) ?: emptyArray()

        val supported = candidates.filter { p ->
            val sizeOk = sizes.contains(Size(p.width.toInt(), p.height.toInt()))
            val stdFpsOk = fpsRanges.any { it.upper >= p.fps.toInt() }
            val hfpsOk = p.fps.toInt() == 60 && supportsMtkHfps60(chars, p.width.toInt(), p.height.toInt())
            sizeOk && (stdFpsOk || hfpsOk)
        }
        return supported.ifEmpty { listOf(MobileVideoProfile(1280u, 720u, 30u, 3500u)) }
    }

    private fun supportsMtkHfps60(chars: CameraCharacteristics, w: Int, h: Int): Boolean {
        return runCatching {
            val modesKey = CameraCharacteristics.Key(
                "com.mediatek.streamingfeature.availableHfpsModes",
                IntArray::class.java,
            )
            val maxResKey = CameraCharacteristics.Key(
                "com.mediatek.streamingfeature.availableHfpsMaxResolutions",
                IntArray::class.java,
            )
            val modes = chars.get(modesKey) ?: return false
            val maxRes = chars.get(maxResKey) ?: return false
            modes.contains(1) && maxRes.size >= 3 && maxRes[0] >= w && maxRes[1] >= h && maxRes[2] >= 60
        }.getOrDefault(false)
    }

    fun setPreviewSurface(surface: Surface?) {
        hasPreviewSurface = surface != null
        handler.post {
            val changed = previewSurface !== surface
            previewSurface = surface
            if (changed && isRunning && cameraDevice != null && encoderSurface != null) {
                createSession(cameraDevice!!, currentProfile)
            }
        }
    }

    fun ensurePreviewRunning() {
        handler.post {
            if (!isRunning && previewSurface?.isValid == true) {
                startInternal(currentProfile)
            }
        }
    }

    fun start(profile: MobileVideoProfile = currentProfile) {
        handler.post {
            startInternal(profile)
        }
    }

    private fun startInternal(profile: MobileVideoProfile) {
        if (isRunning && profile == currentProfile && cameraDevice != null) {
            requestKeyframeInternal()
            return
        }
        stopInternal()
        currentProfile = profile
        isRunning = true
        spsPps = null
        encFrames = 0
        encBytes = 0
        lastStatsMs = System.currentTimeMillis()
        try {
            setupCodec(profile)
            openCamera(profile)
        } catch (e: Exception) {
            Log.e("CamLink", "Encoder start error", e)
            stopInternal()
        }
    }

    fun switchCamera() {
        handler.post {
            useFrontCamera = !useFrontCamera
            val profile = currentProfile
            stopInternal()
            isRunning = true
            spsPps = null
            try {
                setupCodec(profile)
                openCamera(profile)
            } catch (e: Exception) {
                Log.e("CamLink", "Switch camera error", e)
                stopInternal()
            }
        }
    }

    fun updateBitrate(bitrateKbps: Int) {
        handler.post {
            val c = codec ?: return@post
            val params = Bundle().apply {
                putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, bitrateKbps * 1000)
            }
            runCatching { c.setParameters(params) }
        }
    }

    fun requestKeyframe() {
        handler.post { requestKeyframeInternal() }
    }

    fun stop() {
        handler.post { stopInternal() }
    }

    fun release() {
        handler.post {
            stopInternal()
            thread.quitSafely()
        }
    }

    private fun requestKeyframeInternal() {
        val c = codec ?: return
        val params = Bundle().apply {
            putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
        }
        runCatching { c.setParameters(params) }
    }

    private fun stopInternal() {
        isRunning = false
        runCatching { captureSession?.close() }
        captureSession = null
        runCatching { cameraDevice?.close() }
        cameraDevice = null
        runCatching {
            codec?.stop()
            codec?.release()
        }
        codec = null
        runCatching { encoderSurface?.release() }
        encoderSurface = null
    }

    private fun setupCodec(profile: MobileVideoProfile) {
        val w = profile.width.toInt()
        val hPx = profile.height.toInt()
        val fps = profile.fps.toInt()
        val bitrate = profile.bitrateKbps.toInt() * 1000

        fun buildFormat(useHighProfile: Boolean): MediaFormat {
            return MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, hPx).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
                setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR)
                if (Build.VERSION.SDK_INT >= 29) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
                if (Build.VERSION.SDK_INT >= 30) {
                    setInteger(MediaFormat.KEY_LATENCY, 1)
                }
                if (useHighProfile) {
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileHigh)
                    setInteger(MediaFormat.KEY_LEVEL, MediaCodecInfo.CodecProfileLevel.AVCLevel42)
                }
            }
        }

        val mc = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        try {
            mc.configure(buildFormat(useHighProfile = true), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        } catch (_: Exception) {
            mc.reset()
            mc.configure(buildFormat(useHighProfile = false), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        }

        mc.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {}

            override fun onOutputBufferAvailable(
                codec: MediaCodec,
                index: Int,
                info: MediaCodec.BufferInfo,
            ) {
                try {
                    val buf = codec.getOutputBuffer(index) ?: return
                    if (info.size > 0) {
                        buf.position(info.offset)
                        buf.limit(info.offset + info.size)
                        val bytes = ByteArray(info.size)
                        buf.get(bytes)

                        val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                        val isKeyframe = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                        if (isConfig) {
                            spsPps = bytes
                        } else {
                            val payload = if (isKeyframe && spsPps != null) {
                                val header = spsPps!!
                                ByteArray(header.size + bytes.size).also {
                                    System.arraycopy(header, 0, it, 0, header.size)
                                    System.arraycopy(bytes, 0, it, header.size, bytes.size)
                                }
                            } else {
                                bytes
                            }

                            onEncodedH264(payload)

                            encFrames++
                            encBytes += payload.size
                            val now = System.currentTimeMillis()
                            if (now - lastStatsMs >= 1000L) {
                                val kbps = (encBytes * 8) / 1000
                                Log.i("CamLink", "Encoded $encFrames fps ($kbps kbps, ${w}x${hPx})")
                                encFrames = 0
                                encBytes = 0
                                lastStatsMs = now
                            }
                        }
                    }
                } finally {
                    runCatching { codec.releaseOutputBuffer(index, false) }
                }
            }

            override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                Log.e("CamLink", "MediaCodec error", e)
            }

            override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
        }, handler)

        encoderSurface = mc.createInputSurface()
        mc.start()
        codec = mc
    }

    @SuppressLint("MissingPermission")
    private fun openCamera(profile: MobileVideoProfile) {
        val camId = pickCameraId() ?: return
        cameraManager.openCamera(camId, object : CameraDevice.StateCallback() {
            override fun onOpened(camera: CameraDevice) {
                if (!isRunning) {
                    camera.close()
                    return
                }
                cameraDevice = camera
                createSession(camera, profile)
            }

            override fun onDisconnected(camera: CameraDevice) {
                if (cameraDevice === camera) cameraDevice = null
                camera.close()
            }

            override fun onError(camera: CameraDevice, error: Int) {
                Log.e("CamLink", "Camera error: $error")
                if (cameraDevice === camera) cameraDevice = null
                camera.close()
            }
        }, handler)
    }

    @Suppress("DEPRECATION")
    private fun createSession(camera: CameraDevice, profile: MobileVideoProfile) {
        if (!isRunning || cameraDevice !== camera) return
        val encSurface = encoderSurface ?: return
        val targets = mutableListOf(encSurface)
        previewSurface?.takeIf { it.isValid }?.let { targets.add(it) }

        runCatching { captureSession?.close() }
        captureSession = null

        val fps = profile.fps.toInt()
        val chars = cameraManager.getCameraCharacteristics(camera.id)
        val useMtkHfps = fps >= 60 && supportsMtkHfps60(chars, profile.width.toInt(), profile.height.toInt())

        val stateCallback = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(session: CameraCaptureSession) {
                if (!isRunning || cameraDevice !== camera) {
                    runCatching { session.close() }
                    return
                }
                captureSession = session
                val fpsRange = if (useMtkHfps) Range(60, 60) else pickFpsRange(camera.id, fps)
                try {
                    val req = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                        targets.forEach { addTarget(it) }
                        set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fpsRange)
                        if (useMtkHfps) {
                            val key = CaptureRequest.Key(
                                "com.mediatek.streamingfeature.hfpsMode",
                                IntArray::class.java,
                            )
                            set(key, intArrayOf(1))
                        }
                    }
                    session.setRepeatingRequest(req.build(), null, handler)
                    Log.i("CamLink", "Camera streaming ${profile.width}x${profile.height} @ $fpsRange (mtkHfps=$useMtkHfps)")
                } catch (e: Exception) {
                    Log.e("CamLink", "CaptureRequest failed", e)
                }
            }

            override fun onConfigureFailed(session: CameraCaptureSession) {
                Log.e("CamLink", "Camera session configure failed (mtkHfps=$useMtkHfps)")
            }
        }

        if (useMtkHfps && Build.VERSION.SDK_INT >= 28) {
            val outputs = targets.map { OutputConfiguration(it) }
            val sessionParams = camera.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                val key = CaptureRequest.Key(
                    "com.mediatek.streamingfeature.hfpsMode",
                    IntArray::class.java,
                )
                set(key, intArrayOf(1))
                set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, Range(60, 60))
            }.build()
            val exec = Executor { cmd -> handler.post(cmd) }
            val cfg = SessionConfiguration(
                SessionConfiguration.SESSION_REGULAR,
                outputs,
                exec,
                stateCallback,
            ).apply {
                this.sessionParameters = sessionParams
            }
            camera.createCaptureSession(cfg)
        } else {
            camera.createCaptureSession(targets, stateCallback, handler)
        }
    }

    private fun pickFpsRange(camId: String, targetFps: Int): Range<Int> {
        val ranges = cameraManager.getCameraCharacteristics(camId)
            .get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?: return Range(targetFps, targetFps)
        return ranges
            .filter { it.upper == targetFps }
            .maxByOrNull { it.lower }
            ?: ranges.minByOrNull { abs(it.upper - targetFps) }
            ?: Range(targetFps, targetFps)
    }

    private fun pickCameraId(): String? {
        val want = if (useFrontCamera) {
            CameraCharacteristics.LENS_FACING_FRONT
        } else {
            CameraCharacteristics.LENS_FACING_BACK
        }
        return cameraManager.cameraIdList.firstOrNull { id ->
            cameraManager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) == want
        } ?: cameraManager.cameraIdList.firstOrNull()
    }
}
