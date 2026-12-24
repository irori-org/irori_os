package io.github.irori_org.app

import android.app.AlertDialog
import android.os.Bundle
import android.view.inputmethod.EditorInfo
import android.webkit.CookieManager
import android.widget.Button
import android.widget.EditText
import android.widget.TextView
import androidx.activity.ComponentActivity
import java.util.concurrent.Executors

/** Where the person says how their home is reached. */
class SetupActivity : ComponentActivity() {
    private val background = Executors.newSingleThreadExecutor()
    private lateinit var before: Home
    private lateinit var inside: EditText
    private lateinit var outside: EditText
    private lateinit var status: TextView
    private lateinit var save: Button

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
        save.setOnClickListener { check() }
        outside.setOnEditorActionListener { _, action, _ ->
            (action == EditorInfo.IME_ACTION_DONE).also { if (it) check() }
        }
    }

    override fun onDestroy() {
        background.shutdownNow()
        super.onDestroy()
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
        save.isEnabled = false
        status.setText(R.string.checking)
        val known = before.pin.takeIf { before.inside == home }
        background.execute {
            val answer = probe(home, known, CHECK_TIMEOUT_MS)
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                save.isEnabled = true
                status.text = null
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
        save.isEnabled = false
        status.setText(R.string.checking)
        background.execute {
            val answer = probe(home, accepted, CHECK_TIMEOUT_MS)
            runOnUiThread {
                if (isDestroyed) return@runOnUiThread
                save.isEnabled = true
                status.text = null
                when (answer) {
                    Answer.Irori -> keep(Home(home, accepted, away))
                    Answer.NotIrori -> status.setText(R.string.error_home_not_irori)
                    else -> status.setText(R.string.error_home_no_answer)
                }
            }
        }
    }

    private fun keep(home: Home) {
        val moved = (before.inside != null &&
            (before.inside != home.inside || before.pin != home.pin)) ||
            (before.outside != null && before.outside != home.outside)
        // A sign-in must not reach whoever has an old address, or is behind a new certificate.
        if (moved) CookieManager.getInstance().run {
            removeAllCookies(null)
            flush()
        }
        Home.save(this, home)
        setResult(RESULT_OK)
        finish()
    }

    private fun Address.shown() = origin.removePrefix("https://")

    private companion object {
        const val CHECK_TIMEOUT_MS = 6_000
    }
}
