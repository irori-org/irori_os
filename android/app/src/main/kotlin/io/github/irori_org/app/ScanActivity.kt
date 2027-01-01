package io.github.irori_org.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.util.Size
import android.widget.Button
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import java.util.concurrent.Executors

/** Reads the QR code that connects the app, and hands its text back. Keeps no picture. */
class ScanActivity : ComponentActivity() {
    private val reader = Executors.newSingleThreadExecutor()
    private lateinit var hint: TextView
    private var started = false

    private val permission = registerForActivityResult(RequestPermission()) { allowed ->
        if (allowed) start()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_scan)
        keepClearOfSystemBars(findViewById(R.id.root))
        matchBarsToTheme(this, findViewById(R.id.root))
        hint = findViewById(R.id.hint)
        findViewById<Button>(R.id.cancel).setOnClickListener { finish() }
        if (!allowed() && savedInstanceState == null) {
            permission.launch(Manifest.permission.CAMERA)
        }
    }

    /** Also when the person comes back from the phone's settings, where they allowed the camera. */
    override fun onResume() {
        super.onResume()
        if (allowed()) start() else hint.setText(R.string.scan_no_permission)
    }

    private fun allowed() =
        checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    override fun onDestroy() {
        reader.shutdown()
        super.onDestroy()
    }

    private fun start() {
        if (started) return
        started = true
        hint.setText(R.string.scan_hint)
        val coming = ProcessCameraProvider.getInstance(this)
        coming.addListener({
            if (isDestroyed) return@addListener
            try {
                show(coming.get())
            } catch (_: Exception) {
                // No camera, or another app holds it.
                hint.setText(R.string.scan_no_camera)
            }
        }, mainExecutor)
    }

    private fun show(cameras: ProcessCameraProvider) {
        val preview = Preview.Builder().build()
        preview.surfaceProvider = findViewById<PreviewView>(R.id.preview).surfaceProvider
        // The usual 640 x 480 leaves too few points for each square of a code this full.
        val size = ResolutionSelector.Builder()
            .setResolutionStrategy(
                ResolutionStrategy(
                    Size(1280, 960),
                    ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER,
                ),
            )
            .build()
        val analysis = ImageAnalysis.Builder()
            .setResolutionSelector(size)
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
        analysis.setAnalyzer(reader) { image -> image.use(::read) }
        val back = CameraSelector.DEFAULT_BACK_CAMERA
        val camera = if (cameras.hasCamera(back)) back else CameraSelector.DEFAULT_FRONT_CAMERA
        cameras.bindToLifecycle(this, camera, preview, analysis)
    }

    private fun read(image: ImageProxy) {
        // The first plane is how light each point is, which is all a QR code needs.
        val light = image.planes[0]
        val bytes = ByteArray(light.buffer.remaining()).also(light.buffer::get)
        val text = readCode(bytes, light.rowStride, image.width, image.height) ?: return
        runOnUiThread {
            if (isFinishing) return@runOnUiThread
            if (Connection.parse(text) == null) {
                hint.setText(R.string.scan_other)
            } else {
                setResult(RESULT_OK, Intent().putExtra(TEXT, text))
                finish()
            }
        }
    }

    companion object {
        const val TEXT = "text"
    }
}
