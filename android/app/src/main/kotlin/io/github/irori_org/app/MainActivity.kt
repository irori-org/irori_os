package io.github.irori_org.app

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.net.http.SslError
import android.os.Build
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
import androidx.lifecycle.Lifecycle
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
    private val writer = Executors.newSingleThreadExecutor()

    private lateinit var home: Home
    private lateinit var root: FrameLayout
    private lateinit var pageHolder: FrameLayout
    private lateinit var cover: View
    private lateinit var web: WebView

    /** Where the page is from; null while there is no page. */
    private var place: Place? = null
    private var path = "/"
    private var loading = false

    /** Something of the page being loaded is there to see, if not all of it. */
    private var arrived = false

    /** What was at the home address when the page last failed to load from there. */
    private var insideFailure: Answer? = null
    private var outsideFailed = false
    private var forgetHistory = false

    /** Goes up with each connection attempt, so an answer for an earlier one is dropped. */
    private var attempt = 0
    private var stoppedAt: Long? = null

    /**
     * Until when an outside page may still be left for the home address (`elapsedRealtime`). Phones
     * often join Wi-Fi only after the app is open. Over at the first touch: from then on, moving
     * could lose something.
     */
    private var homeUntil = 0L

    /** The page stopped while the app was hidden. It is opened again when someone looks. */
    private var stoppedHidden = false
    private var crashedAt: Long? = null

    /** The title and text on the cover; null while it shows a wait. */
    private var message: Pair<Int, Int>? = null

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

    private val notifications = registerForActivityResult(RequestPermission()) {
        // Without it a download still runs; only its notification is missing.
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
    private val giveUp = Runnable { loadTookTooLong() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        root = findViewById(R.id.root)
        pageHolder = findViewById(R.id.page)
        makeCover()
        keepClearOfSystemBars(root)
        matchBarsToTheme(this, root)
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

    /** Light to dark, or another text size or language, without losing the page. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        window.setBackgroundDrawableResource(R.color.paper)
        web.setBackgroundColor(getColor(R.color.paper))
        matchBarsToTheme(this, root)
        val covered = cover.isVisible
        root.removeView(cover)
        makeCover()
        cover.isVisible = covered
        drawMessage()
    }

    override fun onStart() {
        super.onStart()
        web.onResume()
        if (stoppedHidden) {
            stoppedHidden = false
            connect()
        }
        val now = SystemClock.elapsedRealtime()
        val fresh = stoppedAt?.let { now - it > AWAY_LONG_MS } ?: true
        homeUntil = if (fresh) now + HOME_WAIT_MS else 0
        // Answers at once with the network there is, which also looks again after time away.
        getSystemService(ConnectivityManager::class.java)
            .registerDefaultNetworkCallback(networkChanges)
    }

    override fun onUserInteraction() {
        super.onUserInteraction()
        if (!cover.isVisible) homeUntil = 0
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
        // An answer still on its way must not open a page here.
        attempt++
        main.removeCallbacksAndMessages(null)
        prober.shutdownNow()
        writer.shutdown()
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

    /** There is no page, and no answer that is still on its way will open one. */
    private fun leavePage() {
        attempt++
        loading = false
        place = null
    }

    private fun find() {
        leavePage()
        val mine = attempt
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
        arrived = false
        main.removeCallbacks(giveUp)
        main.postDelayed(giveUp, LOAD_MS)
        web.loadUrl(address.origin + path)
    }

    private fun loadTookTooLong() {
        when {
            !loading -> return
            // Android holds a hidden page back.
            !isStarted() -> main.postDelayed(giveUp, LOAD_MS)
            // Slow, but working: the person can see the rest come in.
            arrived -> loaded()
            else -> loadFailed(Answer.Nobody)
        }
    }

    private fun loaded() {
        loading = false
        main.removeCallbacks(giveUp)
        if (forgetHistory) web.clearHistory()
        forgetHistory = false
        cover.isVisible = false
        // Wi-Fi may have joined meanwhile. Not if the page has just failed to load from home.
        if (place == Place.OUTSIDE && insideFailure == null && mayGoHome()) {
            main.removeCallbacks(recheck)
            main.postDelayed(recheck, SETTLE_MS)
        }
    }

    private fun mayGoHome() = SystemClock.elapsedRealtime() < homeUntil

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
     * address that stopped answering, or to the home address when the app was just opened ([move]).
     */
    private fun lookAgain() {
        // Nothing can answer. The callback says when there is a network again.
        if (getSystemService(ConnectivityManager::class.java).activeNetwork == null) return
        if (!home.isSet || loading) return
        val from = place
        if (from == null) {
            if (message != null) connect()
            return
        }
        val inside = home.inside ?: return
        val outside = home.outside ?: return
        if (home.placeOf(web.url) != from) return
        if (from == Place.OUTSIDE && !mayGoHome()) return
        val mine = attempt
        prober.execute {
            var answer = probe(inside, home.pin, PROBE_MS)
            // One slow answer is no reason to leave a page that works.
            if (answer != Answer.Irori && from == Place.INSIDE) {
                answer = probe(inside, home.pin, PROBE_MS)
            }
            val better = move(from, answer) { answersOutside(outside, PROBE_MS) }
            runOnUiThread {
                if (mine != attempt || loading) return@runOnUiThread
                if (from == Place.OUTSIDE && !mayGoHome()) return@runOnUiThread
                if (better == null) {
                    // At home, neither works yet, for example while mobile data is still starting.
                    // Outside, the home address may still answer in the time it has ([homeUntil]).
                    if (answer != Answer.Irori && isStarted()) {
                        main.removeCallbacks(recheck)
                        main.postDelayed(recheck, RETRY_MS)
                    }
                } else {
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

    private fun makeCover() {
        cover = layoutInflater.inflate(R.layout.cover, root, false)
        // Over the page, and under a camera that fills the screen.
        root.addView(cover, root.indexOfChild(pageHolder) + 1)
        cover.findViewById<Button>(R.id.try_again).setOnClickListener { connect() }
        cover.findViewById<Button>(R.id.change_addresses).setOnClickListener { changeAddresses() }
    }

    private fun showProgress() {
        message = null
        cover.isVisible = true
        drawMessage()
    }

    private fun showMessage(title: Int, body: Int) {
        message = title to body
        cover.isVisible = true
        drawMessage()
    }

    private fun drawMessage() {
        val shown = message
        cover.findViewById<View>(R.id.progress).isVisible = shown == null
        cover.findViewById<View>(R.id.message).isVisible = shown != null
        if (shown == null) return
        cover.findViewById<TextView>(R.id.message_title).setText(shown.first)
        cover.findViewById<TextView>(R.id.message_body).setText(shown.second)
    }

    private fun isStarted() = lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)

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
            val to = home.placeOf(url.toString())
            if (to != null && to == place) return false
            if (to != null) {
                // Written with the home's other address, which may not answer from here.
                val here = place?.let(home::at) ?: return true
                val same = here.origin + Address.pathOf(url.toString())
                // Sent there by the server: asking this address again would go round for ever.
                if (request.isRedirect) failed(same) else view.loadUrl(same)
                return true
            }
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
            if (request.isForMainFrame) pageFailed(request.url.toString())
        }

        override fun onReceivedHttpError(
            view: WebView,
            request: WebResourceRequest,
            response: WebResourceResponse,
        ) {
            if (request.isForMainFrame && meansUnreachable(response.statusCode)) {
                pageFailed(request.url.toString())
            }
        }

        private fun pageFailed(url: String) {
            val lock = home.placeOf(url) == null && place == Place.OUTSIDE
            // Without the sign-in of the lock in front of the home there is no way in from outside.
            if (lock) failed(home.outside?.origin + path) else failed(url)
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
            if (loading && isWanted(url)) loaded()
        }

        override fun onPageCommitVisible(view: WebView, url: String) {
            if (loading && isWanted(url)) arrived = true
        }

        /** Whether [url] is the page being opened, or what may be shown in its place. */
        private fun isWanted(url: String): Boolean {
            val from = home.placeOf(url)
            // From outside, another site is a lock in front of the home, asking for its own
            // sign-in. Nothing stands in front of the home address.
            val lock = from == null && place == Place.OUTSIDE && url.startsWith("https://")
            return lock || (from != null && from == place)
        }

        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            rememberPath()
            leaveFullScreen()
            pageHolder.removeView(view)
            view.destroy()
            makeWebView()
            val now = SystemClock.elapsedRealtime()
            val again = crashedAt?.let { now - it < CRASHED_AGAIN_MS } ?: false
            crashedAt = now
            when {
                !isStarted() -> {
                    leavePage()
                    showProgress()
                    stoppedHidden = true
                }
                // The page itself may be the cause. Opening it for ever would help nobody.
                again -> {
                    leavePage()
                    showMessage(R.string.crashed_title, R.string.crashed_body)
                }
                else -> connect()
            }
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
        val data = DataUrl.parse(url)
        when {
            data != null -> keepFile(data, data.fileName)
            home.placeOf(url) != null -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
                }
                val name = URLUtil.guessFileName(url, disposition, mime)
                val started = try {
                    DownloadService.start(this, url, name, mime)
                    true
                } catch (_: IllegalStateException) {
                    // Android refuses when the file is only offered after the person has left.
                    false
                }
                say(getString(if (started) R.string.downloading else R.string.download_failed_name, name))
            }
            else -> say(getString(R.string.download_failed))
        }
    }

    private fun keepFile(data: DataUrl, name: String) {
        val saver = Downloads(applicationContext)
        writer.execute {
            val said = try {
                saver.keep(data, name)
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
        const val PROBE_MS = 3_000
        const val RETRY_MS = 5_000L
        const val LOAD_MS = 20_000L
        const val HOME_WAIT_MS = 60_000L
        const val CRASHED_AGAIN_MS = 60_000L
        const val SETTLE_MS = 1_000L
        const val AWAY_LONG_MS = 5 * 60 * 1_000L
        val IN_PAGE = setOf("about", "blob", "data")
    }
}
