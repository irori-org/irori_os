package io.github.irori_org.app

import java.net.IDN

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
            val authority = AUTHORITY.find(url)?.value?.substring(SCHEME.length) ?: return null
            // Read by hand: `java.net.URI` finds no host in a name with an underscore or an accent.
            val (name, digits) = HOST_AND_PORT.matchEntire(authority)?.destructured ?: return null
            val port = if (digits.isEmpty()) HTTPS else digits.toIntOrNull() ?: return null
            if (port !in 1..65535) return null
            return Address(asBrowsersWrite(name) ?: return null, port)
        }

        /** A host as it is in a page's address: lowercase, and accents in their ASCII form. */
        private fun asBrowsersWrite(name: String): String? {
            if (name.startsWith("[")) return name.lowercase()
            val ascii = try {
                IDN.toASCII(name, IDN.ALLOW_UNASSIGNED).lowercase()
            } catch (_: IllegalArgumentException) {
                return null
            }
            return ascii.takeIf(NAME::matches)
        }

        /** What follows the origin in [url]: path, query and fragment. "/" if there is nothing. */
        fun pathOf(url: String): String {
            val rest = AUTHORITY.find(url)?.let { url.substring(it.range.last + 1) } ?: return "/"
            return if (rest.startsWith("/")) rest else "/$rest"
        }

        private const val SCHEME = "https://"
        private val HOST_AND_PORT = Regex("""(\[[0-9a-fA-F:.]+]|[^\[\]:@\s]+)(?::([0-9]{1,5}))?""")
        private val NAME = Regex("""[a-z0-9_-]+(\.[a-z0-9_-]+)*\.?""")
        private val AUTHORITY = Regex("^https://[^/?#\\\\]+", RegexOption.IGNORE_CASE)
    }
}
