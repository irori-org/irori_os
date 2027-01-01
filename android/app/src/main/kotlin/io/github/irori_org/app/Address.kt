package io.github.irori_org.app

import android.icu.text.IDNA

/** An address a home is reached at: `https`, a host and a port, and nothing after it. */
data class Address(val host: String, val port: Int) {

    /** As a browser writes this origin: the port only when it isn't https's own. */
    val origin: String get() = if (port == HTTPS) "https://$host" else "https://$host:$port"

    /** Whether [url] is a page of this address. */
    fun owns(url: String?): Boolean = url != null && ofUrl(url) == this

    /** Whether a sign-in at one of the two is sent to the other as well. */
    fun sameHost(other: Address): Boolean = host.removeSuffix(".") == other.host.removeSuffix(".")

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

        /**
         * A host as WebView writes it in a page's address. Any other spelling would not be
         * recognised as the home's own once the page is open.
         */
        private fun asBrowsersWrite(name: String): String? {
            if (name.startsWith("[")) return shortIpv6(name.substring(1, name.length - 1))
            val ascii = if (name.all { it.code < 128 }) name.lowercase() else toAscii(name)
            if (ascii == null || !NAME.matches(ascii)) return null
            // Browsers read a name that ends in a number as an IPv4 address, and rewrite unusual
            // ones: `192.168.1.020` is 192.168.1.16 to them.
            val numeric = NUMBER.matches(ascii.removeSuffix(".").substringAfterLast('.'))
            return ascii.takeIf { !numeric || ipv4(it) != null }
        }

        /** By the rules browsers follow. Older ones turn `ß` into `ss`, which is another name. */
        private fun toAscii(name: String): String? {
            val rules = IDNA.getUTS46Instance(
                IDNA.NONTRANSITIONAL_TO_ASCII or IDNA.CHECK_BIDI or IDNA.CHECK_CONTEXTJ,
            )
            val info = IDNA.Info()
            val ascii = rules.nameToASCII(name, StringBuilder(), info).toString()
            return ascii.takeIf { !info.hasErrors() }
        }

        /** The four numbers of a plain IPv4 address, or null. */
        private fun ipv4(text: String): List<Int>? = text.split('.')
            .map { part -> part.toIntOrNull()?.takeIf { it in 0..255 && "$it" == part } ?: return null }
            .takeIf { it.size == 4 }

        /** An IPv6 address in its one short form, in brackets, or null if it isn't one. */
        private fun shortIpv6(text: String): String? {
            val halves = text.split("::")
            if (halves.size > 2) return null
            val sides = halves.mapIndexed { at, half ->
                groups(half, mayEndInIpv4 = at == halves.lastIndex) ?: return null
            }
            val missing = 8 - sides.sumOf { it.size }
            if (if (halves.size == 1) missing != 0 else missing < 1) return null
            val all = if (halves.size == 1) sides[0] else sides[0] + List(missing) { 0 } + sides[1]

            // The longest run of zeros is left out: the first of equals, and never a single one.
            var from = 0
            var length = 1
            for (start in all.indices) {
                val run = all.drop(start).takeWhile { it == 0 }.size
                if (run > length) {
                    from = start
                    length = run
                }
            }
            fun written(part: List<Int>) = part.joinToString(":") { it.toString(16) }
            if (length == 1) return "[${written(all)}]"
            return "[${written(all.take(from))}::${written(all.drop(from + length))}]"
        }

        private fun groups(half: String, mayEndInIpv4: Boolean): List<Int>? {
            if (half.isEmpty()) return emptyList()
            val parts = half.split(':')
            return parts.flatMapIndexed { at, part ->
                if (mayEndInIpv4 && at == parts.lastIndex && '.' in part) {
                    val (a, b, c, d) = ipv4(part) ?: return null
                    listOf(a * 256 + b, c * 256 + d)
                } else {
                    if (part.length > 4) return null
                    listOf(part.toIntOrNull(16) ?: return null)
                }
            }
        }

        /** What follows the origin in [url]: path, query and fragment. "/" if there is nothing. */
        fun pathOf(url: String): String {
            val rest = AUTHORITY.find(url)?.let { url.substring(it.range.last + 1) } ?: return "/"
            return if (rest.startsWith("/")) rest else "/$rest"
        }

        private const val SCHEME = "https://"
        private val HOST_AND_PORT = Regex("""(\[[0-9a-fA-F:.]+]|[^\[\]:@\s]+)(?::([0-9]{1,5}))?""")
        private val NAME = Regex("""[a-z0-9_-]+(\.[a-z0-9_-]+)*\.?""")
        private val NUMBER = Regex("""[0-9]+|0x[0-9a-f]*""")
        private val AUTHORITY = Regex("^https://[^/?#\\\\]+", RegexOption.IGNORE_CASE)
    }
}
