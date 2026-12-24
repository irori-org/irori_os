package io.github.irori_org.app

import java.net.URI
import java.net.URISyntaxException

/** An address a home is reached at: `https`, a host and a port, and nothing after it. */
data class Address(val host: String, val port: Int) {

    /** As a browser writes this origin: the port only when it isn't https's own. */
    val origin: String get() = if (port == HTTPS) "https://$host" else "https://$host:$port"

    /** Whether [url] is a page of this address. */
    fun owns(url: String?): Boolean = url != null && ofUrl(url) == this

    sealed interface Parsed {
        data class Good(val address: Address) : Parsed
        data object Empty : Parsed
        data object Invalid : Parsed
        /** `http://` was asked for. The app never sends a sign-in unencrypted. */
        data object NotHttps : Parsed
    }

    companion object {
        private const val HTTPS = 443

        /** Reads what a person typed: a bare host, one with a port, or a pasted https address. */
        fun parse(typed: String): Parsed {
            val text = typed.trim()
            if (text.isEmpty()) return Parsed.Empty
            if (text.startsWith("http://", ignoreCase = true)) return Parsed.NotHttps
            val address = ofUrl(if ("://" in text) text else "https://$text")
            return if (address == null) Parsed.Invalid else Parsed.Good(address)
        }

        /** The https origin of [url], or null if it has none. */
        fun ofUrl(url: String): Address? {
            val origin = AUTHORITY.find(url)?.value ?: return null
            val uri = try {
                // Only the origin: a page's path may hold what `URI` refuses.
                URI(origin)
            } catch (_: URISyntaxException) {
                return null
            }
            val host = uri.host ?: return null
            if (uri.userInfo != null) return null
            val port = if (uri.port == -1) HTTPS else uri.port
            if (port !in 1..65535) return null
            return Address(host.lowercase(), port)
        }

        /** What follows the origin in [url]: path, query and fragment. "/" if there is nothing. */
        fun pathOf(url: String): String {
            val rest = AUTHORITY.find(url)?.let { url.substring(it.range.last + 1) } ?: return "/"
            return if (rest.startsWith("/")) rest else "/$rest"
        }

        private val AUTHORITY = Regex("^https://[^/?#\\\\]+", RegexOption.IGNORE_CASE)
    }
}
