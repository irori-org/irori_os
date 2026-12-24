package io.github.irori_org.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.net.http.SslError
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.RenderProcessGoneDetail
import android.webkit.SslErrorHandler
import android.webkit.URLUtil
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.addCallback
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.core.view.isVisible
import java.util.concurrent.Executors

/**
 * Irori's own page, full screen, from whichever of the home's addresses answers.
 *
 * The page gets no way to call this app. Extensions draw their pages in frames inside it, and
 * `addJavascriptInterface` would hand itself to those too. If the page ever needs the app, use
 * `WebViewCompat.addWebMessageListener`, and answer the main frame only.
 */
class MainActivity : ComponentActivity() {
    private val main = Handler(Looper.getMainLooper())
    private val prober = Executors.newSingleThreadExecutor()
    private val downloader = Executors.newSingleThreadExecutor()

    private lateinit var home: Home
    private lateinit var root: FrameLayout
    private lateinit var pageHolder: FrameLayout
    private lateinit var cover: View
    private lateinit var web: WebView

    /** Where the page is from; null while there is no page. */
    private var place: Place? = null
    private var path = "/"
    private var loading = false

    /** What was at the home address when the page last failed to load from there. */
    private var insideFailure: Answer? = null
    private var outsideFailed = false
    private var forgetHistory = false

    /** Goes up with each connection attempt, so an answer for an earlier one is dropped. */
    private var attempt = 0
    private var stoppedAt: Long? = null
    private var awayLong = false

    private var fullScreen: View? = null
    private var fullScreenDone: WebChromeClient.CustomViewCallback? = null
    private var fileWanted: ValueCallback<Array<Uri>>? = null
    private var microphoneWanted: PermissionRequest? = null

    private val setup = registerForActivityResult(StartActivityForResult()) { result ->
        if (result.resultCode == RESULT_OK) {
            home = Home.load(this)
            path = "/"
            connect()
        } else if (!home.isSet) {
            finish()
        }
    }

    private val files = registerForActivityResult(StartActivityForResult()) { result ->
        fileWanted?.onReceiveValue(chosen(result.resultCode, result.data))
        fileWanted = null
    }

    private val microphone = registerForActivityResult(RequestPermission()) { allowed ->
        microphoneWanted?.let { if (allowed) grantMicrophone(it) else it.deny() }
        microphoneWanted = null
    }

    private val networkChanges = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = later()
        override fun onLost(network: Network) = later()

        // Moving from Wi-Fi to mobile data says several things at once; one look is enough.
        private fun later() {
            main.removeCallbacks(recheck)
            main.postDelayed(recheck, SETTLE_MS)
        }
    }
    private val recheck = Runnable { lookAgain() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        root = findViewById(R.id.root)
        pageHolder = findViewById(R.id.page)
        cover = findViewById(R.id.cover)
        keepClearOfSystemBars(root)
        matchBarsToTheme(this, root)
        findViewById<Button>(R.id.try_again).setOnClickListener { connect() }
        findViewById<Button>(R.id.change_addresses).setOnClickListener { changeAddresses() }
        onBackPressedDispatcher.addCallback(this) { back() }

        home = Home.load(this)
        path = savedInstanceState?.getString(PATH) ?: "/"
        makeWebView()
        when {
            home.isSet -> {
                connect()
                if (savedInstanceState == null) openAddressesIfAsked(intent)
            }
            savedInstanceState == null -> changeAddresses()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openAddressesIfAsked(intent)
    }

    override fun onStart() {
        super.onStart()
        web.onResume()
        awayLong = stoppedAt?.let { SystemClock.elapsedRealtime() - it > AWAY_LONG_MS } ?: false
        // Answers at once with the network there is, which also looks again after time away.
        getSystemService(ConnectivityManager::class.java)
            .registerDefaultNetworkCallback(networkChanges)
    }

    override fun onStop() {
        getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networkChanges)
        main.removeCallbacks(recheck)
        stoppedAt = SystemClock.elapsedRealtime()
        web.onPause()
        // A sign-in just made is otherwise lost if Android closes the app.
        CookieManager.getInstance().flush()
        super.onStop()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        rememberPath()
        outState.putString(PATH, path)
    }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        prober.shutdownNow()
        downloader.shutdown()
        web.destroy()
        super.onDestroy()
    }

    // Which address

    /** Finds an address that answers, and opens the page there. */
    private fun connect() {
        insideFailure = null
        outsideFailed = false
        find()
    }

    private fun find() {
        val mine = ++attempt
        loading = false
        place = null
        web.stopLoading()
        showProgress()
        val inside = home.inside
        if (inside == null || insideFailure != null) {
            go(choose(home, insideFailure, outsideFailed))
            return
        }
        prober.execute {
            val answer = probe(inside, home.pin, PROBE_MS)
            runOnUiThread { if (mine == attempt) go(choose(home, answer, outsideFailed)) }
        }
    }

    private fun go(next: Next) = when (next) {
        is Next.Go -> open(next.place)
        Next.Stranger -> showMessage(R.string.changed_title, R.string.changed_body)
        Next.Unreachable -> showMessage(
            R.string.unreachable_title,
            when {
                home.outside == null -> R.string.unreachable_home_only
                home.inside == null -> R.string.unreachable_outside_only
                else -> R.string.unreachable_both
            },
        )
    }

    private fun open(where: Place) {
        val address = home.at(where) ?: return
        place = where
        loading = true
        // Going back must not lead to the other address.
        forgetHistory = true
        web.loadUrl(address.origin + path)
    }

    /** The page did not load from where it was opened, because of [why]. */
    private fun loadFailed(why: Answer) {
        if (!loading) return
        when (place) {
            Place.INSIDE -> insideFailure = why
            Place.OUTSIDE -> outsideFailed = true
            null -> return
        }
        find()
    }

    /**
     * The network changed, or the person came back. A page that still works is left alone, because
     * loading it again would lose what they were typing. So the page moves only away from an
     * address that stopped answering, or back to the home address after a while away.
     */
    private fun lookAgain() {
        val wasAwayLong = awayLong
        awayLong = false
        if (!home.isSet || loading) return
        if (place == null) {
            if (findViewById<View>(R.id.message).isVisible) connect()
            return
        }
        val inside = home.inside ?: return
        if (home.outside == null || home.placeOf(web.url) != place) return
        if (place == Place.OUTSIDE && !wasAwayLong) return
        val mine = attempt
        prober.execute {
            var answer = probe(inside, home.pin, PROBE_MS)
            // One slow answer is no reason to leave a page that works.
            if (answer != Answer.Irori && place == Place.INSIDE) {
                answer = probe(inside, home.pin, PROBE_MS)
            }
            runOnUiThread {
                if (mine != attempt || loading) return@runOnUiThread
                val better = if (answer == Answer.Irori) Place.INSIDE else Place.OUTSIDE
                if (better != place) {
                    rememberPath()
                    attempt++
                    insideFailure = null
                    outsideFailed = false
                    showProgress()
                    open(better)
                }
            }
        }
    }

    private fun rememberPath() {
        val url = web.url
        if (url != null && home.placeOf(url) != null) path = Address.pathOf(url)
    }

    private fun changeAddresses() = setup.launch(Intent(this, SetupActivity::class.java))

    private fun openAddressesIfAsked(intent: Intent) {
        if (intent.action == ADDRESSES) changeAddresses()
    }

    // What is on screen

    private fun showProgress() {
        cover.isVisible = true
        findViewById<View>(R.id.progress).isVisible = true
        findViewById<View>(R.id.message).isVisible = false
    }

    private fun showMessage(title: Int, body: Int) {
        cover.isVisible = true
        findViewById<View>(R.id.progress).isVisible = false
        findViewById<View>(R.id.message).isVisible = true
        findViewById<TextView>(R.id.message_title).setText(title)
        findViewById<TextView>(R.id.message_body).setText(body)
    }

    private fun back() {
        when {
            fullScreen != null -> leaveFullScreen()
            !cover.isVisible && web.canGoBack() -> web.goBack()
            else -> moveTaskToBack(true)
        }
    }

    private fun leaveFullScreen() {
        val view = fullScreen ?: return
        fullScreen = null
        root.removeView(view)
        keepClearOfSystemBars(root)
        ViewCompat.requestApplyInsets(root)
        WindowCompat.getInsetsController(window, root).show(WindowInsetsCompat.Type.systemBars())
        fullScreenDone?.onCustomViewHidden()
        fullScreenDone = null
    }

    @SuppressLint("SetJavaScriptEnabled") // The page is Irori's, and is a program.
    private fun makeWebView() {
        web = WebView(this)
        web.setBackgroundColor(getColor(R.color.paper))
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            // A camera's live video starts by itself, as in a browser.
            mediaPlaybackRequiresUserGesture = false
            allowFileAccess = false
            allowContentAccess = false
        }
        CookieManager.getInstance().setAcceptThirdPartyCookies(web, false)
        web.webViewClient = Page()
        web.webChromeClient = Chrome()
        web.setDownloadListener { url, _, disposition, mime, _ -> download(url, disposition, mime) }
        val fill = ViewGroup.LayoutParams.MATCH_PARENT
        pageHolder.addView(web, FrameLayout.LayoutParams(fill, fill))
    }

    private inner class Page : WebViewClient() {
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            val url = request.url
            val web = url.scheme == "https" || url.scheme == "http"
            if (!request.isForMainFrame) return !web && url.scheme !in IN_PAGE
            if (home.placeOf(url.toString()) != null) return false
            // A lock in front of the home, such as Cloudflare Access, sends the page to its own
            // sign-in and back.
            val signingIn = request.isRedirect || home.placeOf(view.url) == null
            if (url.scheme == "https" && place == Place.OUTSIDE && signingIn) return false
            if (web && request.hasGesture()) openElsewhere(url)
            return true
        }

        // Passes one certificate only: the one the person accepted, at the address they accepted
        // it for (`Home.accepts`).
        @SuppressLint("WebViewClientOnReceivedSslError")
        override fun onReceivedSslError(view: WebView, handler: SslErrorHandler, error: SslError) {
            val shown = error.certificate.x509Certificate?.let { fingerprint(it.encoded) }
            if (home.accepts(error.url, shown)) {
                handler.proceed()
            } else {
                handler.cancel()
                // Only the page itself: a picture or a live update that is refused is not a
                // reason to leave a page that is already there.
                if (loading || samePage(error.url, view.url)) {
                    failed(error.url, Answer.Stranger(shown.orEmpty()))
                }
            }
        }

        override fun onReceivedError(
            view: WebView,
            request: WebResourceRequest,
            error: WebResourceError,
        ) {
            if (request.isForMainFrame) failed(request.url.toString())
        }

        override fun onReceivedHttpError(
            view: WebView,
            request: WebResourceRequest,
            response: WebResourceResponse,
        ) {
            if (request.isForMainFrame && meansUnreachable(response.statusCode)) {
                failed(request.url.toString())
            }
        }

        /** The page at [url] did not load. An address already left is old news. */
        private fun failed(url: String, why: Answer = Answer.Nobody) {
            val from = home.placeOf(url)
            if (from == null || from != place) return
            if (!loading) {
                // The page loaded itself again, for example after a restart of Irori.
                path = Address.pathOf(url)
                insideFailure = null
                outsideFailed = false
                loading = true
            }
            loadFailed(why)
        }

        private fun samePage(one: String?, other: String?) =
            one != null && one.substringBefore('#') == other?.substringBefore('#')

        override fun onPageFinished(view: WebView, url: String) {
            if (!loading) return
            val from = home.placeOf(url)
            // Another site here is a lock in front of the home, asking for its own sign-in.
            if (from != place && !(from == null && url.startsWith("https://"))) return
            loading = false
            if (forgetHistory) view.clearHistory()
            forgetHistory = false
            cover.isVisible = false
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            rememberPath()
            leaveFullScreen()
            pageHolder.removeView(view)
            view.destroy()
            makeWebView()
            connect()
            return true
        }
    }

    private inner class Chrome : WebChromeClient() {
        override fun onShowCustomView(view: View, callback: CustomViewCallback) {
            if (fullScreen != null) {
                callback.onCustomViewHidden()
                return
            }
            fullScreen = view
            fullScreenDone = callback
            val fill = ViewGroup.LayoutParams.MATCH_PARENT
            view.setBackgroundColor(android.graphics.Color.BLACK)
            root.addView(view, FrameLayout.LayoutParams(fill, fill))
            ViewCompat.setOnApplyWindowInsetsListener(root, null)
            root.setPadding(0, 0, 0, 0)
            WindowCompat.getInsetsController(window, root).apply {
                systemBarsBehavior =
                    WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                hide(WindowInsetsCompat.Type.systemBars())
            }
        }

        override fun onHideCustomView() = leaveFullScreen()

        override fun onPermissionRequest(request: PermissionRequest) {
            // The microphone, for the home's own page. Nothing else, and nobody else: an
            // extension's frame has an origin of its own.
            val microphoneOnly =
                request.resources.contentEquals(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))
            val from = home.placeOf(request.origin.toString())
            if (!microphoneOnly || from == null || from != place) {
                request.deny()
                return
            }
            val permission = Manifest.permission.RECORD_AUDIO
            if (checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
                grantMicrophone(request)
            } else {
                microphoneWanted?.deny()
                microphoneWanted = request
                microphone.launch(permission)
            }
        }

        override fun onPermissionRequestCanceled(request: PermissionRequest) {
            if (microphoneWanted == request) microphoneWanted = null
        }

        override fun onShowFileChooser(
            view: WebView,
            callback: ValueCallback<Array<Uri>>,
            params: FileChooserParams,
        ): Boolean {
            fileWanted?.onReceiveValue(null)
            fileWanted = callback
            val pictures = params.acceptTypes.isNotEmpty() &&
                params.acceptTypes.all { it.startsWith("image/") }
            val pick = Intent(Intent.ACTION_GET_CONTENT)
                .addCategory(Intent.CATEGORY_OPENABLE)
                // Android does not know every ending the page lists, such as a backup's `.enc`,
                // and would show those files greyed out.
                .setType(if (pictures) "image/*" else "*/*")
                .putExtra(
                    Intent.EXTRA_ALLOW_MULTIPLE,
                    params.mode == FileChooserParams.MODE_OPEN_MULTIPLE,
                )
            try {
                files.launch(pick)
            } catch (_: ActivityNotFoundException) {
                fileWanted = null
                say(getString(R.string.no_file_picker))
                return false
            }
            return true
        }
    }

    private fun grantMicrophone(request: PermissionRequest) =
        request.grant(arrayOf(PermissionRequest.RESOURCE_AUDIO_CAPTURE))

    private fun chosen(result: Int, data: Intent?): Array<Uri>? {
        if (result != Activity.RESULT_OK || data == null) return null
        val several = data.clipData ?: return data.data?.let { arrayOf(it) }
        return Array(several.itemCount) { several.getItemAt(it).uri }
    }

    private fun openElsewhere(url: Uri) {
        try {
            startActivity(
                Intent(Intent.ACTION_VIEW, url)
                    .addCategory(Intent.CATEGORY_BROWSABLE),
            )
        } catch (_: ActivityNotFoundException) {
            say(getString(R.string.no_app_for_link))
        }
    }

    private fun download(url: String, disposition: String?, mime: String?) {
        val saver = Downloads(applicationContext)
        val data = DataUrl.parse(url)
        val from = home.placeOf(url)
        val name = if (data != null) "irori.txt" else URLUtil.guessFileName(url, disposition, mime)
        val work: () -> Unit = when {
            data != null -> { -> saver.keep(data, name) }
            from != null -> {
                val pin = home.pin.takeIf { from == Place.INSIDE }
                val cookie = CookieManager.getInstance().getCookie(url);
                { saver.fetch(url, name, mime, pin, cookie) }
            }
            else -> {
                say(getString(R.string.download_failed))
                return
            }
        }
        say(getString(R.string.downloading, name))
        downloader.execute {
            val said = try {
                work()
                getString(R.string.downloaded, name)
            } catch (_: Exception) {
                getString(R.string.download_failed)
            }
            main.post { say(said) }
        }
    }

    private fun say(text: String) =
        Toast.makeText(applicationContext, text, Toast.LENGTH_LONG).show()

    private companion object {
        const val ADDRESSES = "io.github.irori_org.app.ADDRESSES"
        const val PATH = "path"
        const val PROBE_MS = 2_000
        const val SETTLE_MS = 1_000L
        const val AWAY_LONG_MS = 5 * 60 * 1_000L
        val IN_PAGE = setOf("about", "blob", "data")
    }
}
