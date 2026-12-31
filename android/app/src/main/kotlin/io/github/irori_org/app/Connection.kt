package io.github.irori_org.app

/**
 * What the QR code in Irori's settings holds (`connect.rs` in `irori-ui`): where the home is, the
 * certificate it shows there, and a code that signs in once.
 */
data class Connection(
    val inside: Address?,
    val outside: Address?,
    val fingerprint: String?,
    val code: String,
) {
    companion object {
        private const val MARK = "Irori phone 1"
        private val FINGERPRINT = Regex("([0-9A-F]{2}:){31}[0-9A-F]{2}")
        private val CODE = Regex("[0-9a-f]{64}")

        /** Reads the text of a code, one thing a line. Null if it isn't one of Irori's. */
        fun parse(text: String): Connection? {
            val lines = text.split('\n')
            if (lines.size < 5 || lines[0] != MARK) return null
            val (inside, outside) = lines.subList(1, 3).map { line ->
                when (val parsed = Address.parse(line)) {
                    is Address.Parsed.Good -> parsed.address
                    Address.Parsed.Empty -> null
                    else -> return null
                }
            }
            if (inside == null && outside == null) return null
            // Sign-ins belong to a host, whatever the port. With one host at both addresses, the
            // code's certificate would vouch for a machine that is sent the outside sign-in too.
            if (inside != null && outside != null && inside.sameHost(outside)) return null
            val fingerprint = lines[3].ifEmpty { null }
            if (fingerprint != null && !FINGERPRINT.matches(fingerprint)) return null
            if (!CODE.matches(lines[4])) return null
            return Connection(inside, outside, fingerprint, lines[4])
        }
    }
}

/** What came of using a [Connection]. Only [Yes] is worth saving anything of. */
sealed interface Connected {
    /** [cookies] sign in, and go to the addresses [at] which Irori is known to be. */
    data class Yes(val home: Home, val cookies: List<String>, val at: List<Address>) : Connected
    /** Irori answered, and did not take the code. */
    data object Refused : Connected
    /** The home address shows another certificate than the code says. It was sent nothing. */
    data object Stranger : Connected
    data object Unreachable : Connected
}

/**
 * Signs in at whichever address Irori answers at. The certificate comes from the code, so nobody
 * has to compare it. Anyone can print a code, so it counts only once Irori has taken the sign-in
 * in it: until then neither its certificate nor its addresses are to be believed. Blocks.
 */
fun connect(
    to: Connection,
    probe: (Address, String?) -> Answer,
    signIn: (Address, String?, String) -> List<String>?,
): Connected {
    val home = Home(to.inside, to.fingerprint.takeIf { to.inside != null }, to.outside)
    val inside = to.inside?.let { probe(it, home.pin) }
    if (to.inside != null && inside == Answer.Irori) {
        val cookies = signIn(to.inside, home.pin, to.code) ?: return Connected.Refused
        // The outside address may be mistyped, and a sign-in lasts longer than a code.
        val away = to.outside?.takeIf { probe(it, null) == Answer.Irori }
        return Connected.Yes(home, cookies, listOfNotNull(to.inside, away))
    }
    // Away from home another machine can have the same address. The outside one still works. Only
    // Irori is given the code there: the address may be mistyped.
    if (to.outside != null && probe(to.outside, null) == Answer.Irori) {
        val cookies = signIn(to.outside, null, to.code) ?: return Connected.Refused
        // At home only the certificate in the code is let in, when it has one.
        val there = to.inside?.takeIf { home.pin != null }
        return Connected.Yes(home, cookies, listOfNotNull(there, to.outside))
    }
    return if (inside is Answer.Stranger) Connected.Stranger else Connected.Unreachable
}
