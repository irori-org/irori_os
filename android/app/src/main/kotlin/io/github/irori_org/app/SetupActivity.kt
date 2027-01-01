package io.github.irori_org.app

import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.inputmethod.EditorInfo
import android.webkit.CookieManager
import android.widget.Button
import android.widget.EditText
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult
import androidx.core.view.isVisible
import java.util.concurrent.Executors

/** Where the person says how their home is reached. */
class SetupActivity : ComponentActivity() {
    private val background = Executors.newSingleThreadExecutor()
    private lateinit var before: Home
    private lateinit var inside: EditText
    private lateinit var outside: EditText
    private lateinit var status: TextView
    private lateinit var save: Button
    private lateinit var scan: Button

    private val scanner = registerForActivityResult(StartActivityForResult()) { result ->
        val text = result.data?.getStringExtra(ScanActivity.TEXT)
        if (result.resultCode == RESULT_OK && text != null) offer(Connection.parse(text))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_setup)
        keepClearOfSystemBars(findViewById(R.id.root))
        matchBarsToTheme(this, findViewById(R.id.root))
        before = Home.load(this)
        inside = findViewById(R.id.home)
        outside = findViewById(R.id.outside)
        status = findViewById(R.id.status)
        save = findViewById(R.id.save)
        if (savedInstanceState == null) {
            inside.setText(before.inside?.shown())
            outside.setText(before.outside?.shown())
        }
        scan = findViewById(R.id.scan)
        save.setOnClickListener { check() }
        scan.isVisible = packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
        scan.setOnClickListener {
            status.text = null
            scanner.launch(Intent(this, ScanActivity::class.java))
        }
        outside.setOnEditorActionListener { _, action, _ ->
            (action == EditorInfo.IME_ACTION_DONE).also { if (it) check() }
        }
    }

    override fun onDestroy() {
        background.shutdownNow()
        super.onDestroy()
    }

    /** Says where the code leads before anything is sent: anyone can print a QR code. */
    private fun offer(to: Connection?) {
        if (to == null) {
            status.setText(R.string.error_not_irori_code)
            return
        }
        val where = listOfNotNull(to.inside, to.outside).joinToString("\n") { it.shown() }
        AlertDialog.Builder(this)
            .setTitle(R.string.connect_title)
            .setMessage(getString(R.string.connect_body, where))
            .setNegativeButton(R.string.cancel, null)
            .setPositiveButton(R.string.connect) { _, _ -> if (replaces(to)) warn(to) else use(to) }
            .show()
    }

    /** Whether [to] has another certificate for the home address that is already saved. */
    private fun replaces(to: Connection) =
        to.inside != null && before.inside == to.inside && before.pin != to.fingerprint

    private fun warn(to: Connection) {
        AlertDialog.Builder(this)
            .setTitle(R.string.certificate_changed_title)
            .setMessage(getString(R.string.code_certificate_changed, to.fingerprint.orEmpty()))
            .setNegativeButton(R.string.cancel, null)
            .setPositiveButton(R.string.certificate_accept) { _, _ -> use(to) }
            .show()
    }

    private fun use(to: Connection) {
        busy(R.string.connecting)
        background.execute {
            val result = connect(
                to,
                { address, pin -> probe(address, pin, CHECK_TIMEOUT_MS) },
                { address, pin, code -> signInWith(address, pin, code, CHECK_TIMEOUT_MS) },
            )
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                ready()
                when (result) {
                    is Connected.Yes -> keep(result.home, result.at, result.cookies)
                    Connected.Refused -> status.setText(R.string.error_code_refused)
                    Connected.Stranger -> status.setText(R.string.error_code_certificate)
                    Connected.Unreachable -> status.setText(R.string.error_code_no_answer)
                }
            }
        }
    }

    private fun busy(why: Int) {
        save.isEnabled = false
        scan.isEnabled = false
        status.setText(why)
    }

    private fun ready() {
        save.isEnabled = true
        scan.isEnabled = true
        status.text = null
    }

    private fun check() {
        if (!save.isEnabled) return
        status.text = null
        val (insideOk, home) = read(inside)
        val (outsideOk, away) = read(outside)
        if (!insideOk || !outsideOk) return
        when {
            home == null && away == null -> status.setText(R.string.error_no_address)
            home == null -> keep(Home(null, null, away))
            home == away -> status.setText(R.string.error_same_address)
            else -> ask(home, away)
        }
    }

    /** What is in [field]. False when it can't be used, with the reason shown on the field. */
    private fun read(field: EditText): Pair<Boolean, Address?> {
        val wrong = when (val parsed = Address.parse(field.text.toString())) {
            is Address.Parsed.Good -> return true to parsed.address
            Address.Parsed.Empty -> return true to null
            Address.Parsed.NotHttps -> R.string.error_https_only
            Address.Parsed.Invalid -> R.string.error_not_an_address
        }
        field.error = getString(wrong)
        field.requestFocus()
        return false to null
    }

    private fun ask(home: Address, away: Address?) {
        busy(R.string.checking)
        val known = before.pin.takeIf { before.inside == home }
        background.execute {
            val answer = probe(home, known, CHECK_TIMEOUT_MS)
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                ready()
                // An address that is already saved needs no answer: the person may be away from home,
                // here to add the outside one.
                val saved = before.inside == home
                when (answer) {
                    Answer.Irori -> keep(Home(home, known, away))
                    is Answer.Stranger -> confirm(home, away, answer.fingerprint, saved)
                    else if saved -> keep(Home(home, known, away))
                    Answer.NotHttps -> status.setText(R.string.error_home_no_https)
                    Answer.NotIrori -> status.setText(R.string.error_home_not_irori)
                    Answer.Nobody -> status.setText(R.string.error_home_no_answer)
                }
            }
        }
    }

    /** [saved]: the home address is not new, so its certificate is not the one it had before. */
    private fun confirm(home: Address, away: Address?, shown: String, saved: Boolean) {
        val title = if (saved) R.string.certificate_changed_title else R.string.certificate_title
        val body = if (saved) R.string.certificate_changed_body else R.string.certificate_body
        val dialog = AlertDialog.Builder(this)
            .setTitle(title)
            .setMessage(getString(body, shown))
            .setNegativeButton(R.string.cancel, null)
            // Asked again with the certificate accepted: now it is told apart from a server that
            // isn't Irori, which an unknown certificate hides.
            .setPositiveButton(R.string.certificate_accept) { _, _ -> verify(home, away, shown) }
        if (saved) dialog.setNeutralButton(R.string.certificate_keep) { _, _ ->
            keep(Home(home, before.pin, away))
        }
        dialog.show()
    }

    private fun verify(home: Address, away: Address?, accepted: String) {
        busy(R.string.checking)
        background.execute {
            val answer = probe(home, accepted, CHECK_TIMEOUT_MS)
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                ready()
                when (answer) {
                    Answer.Irori -> keep(Home(home, accepted, away))
                    Answer.NotIrori -> status.setText(R.string.error_home_not_irori)
                    else -> status.setText(R.string.error_home_no_answer)
                }
            }
        }
    }

    /** Saves [home], and the sign-in [cookies] of a scanned code for the addresses [at]. */
    private fun keep(
        home: Home,
        at: List<Address> = emptyList(),
        cookies: List<String> = emptyList(),
    ) {
        val jar = CookieManager.getInstance()
        busy(R.string.connecting)
        // Each step waits for the one before: removing is not done when the call returns, and
        // would take a new sign-in along.
        val done = {
            jar.flush()
            Home.save(applicationContext, home)
            setResult(RESULT_OK)
            finish()
        }
        val signIn = {
            // One sign-in for both addresses: they are the same Irori.
            val all = at.flatMap { address ->
                cookies.map { address.origin to it }
            }
            var left = all.size
            if (left == 0) done()
            for ((origin, cookie) in all) jar.setCookie(origin, cookie) { if (--left == 0) done() }
        }
        if (before.mustForgetSignIns(home)) jar.removeAllCookies { signIn() } else signIn()
    }

    private fun Address.shown() = origin.removePrefix("https://")

    private companion object {
        const val CHECK_TIMEOUT_MS = 6_000
    }
}
