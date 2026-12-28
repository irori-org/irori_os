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
            if (inside == null && outside == null || inside == outside) return null
            val fingerprint = lines[3].ifEmpty { null }
            if (fingerprint != null && !FINGERPRINT.matches(fingerprint)) return null
            if (!CODE.matches(lines[4])) return null
            return Connection(inside, outside, fingerprint, lines[4])
        }
    }
}

/** What came of using a [Connection]. */
sealed interface Connected {
    /** [cookies] sign in at both addresses. Null if the code was not taken: it is typed then. */
    data class Yes(val home: Home, val cookies: List<String>?) : Connected
    /** The home address shows another certificate than the code says. It was sent nothing. */
    data object Stranger : Connected
    data object Unreachable : Connected
}

/**
 * Signs in at whichever address answers. The certificate comes from the code, so nobody has to
 * compare it, and a machine that shows another one is never offered to the person. Blocks.
 */
fun connect(
    to: Connection,
    probe: (Address, String?) -> Answer,
    answersOutside: (Address) -> Boolean,
    signIn: (Address, String?, String) -> List<String>?,
): Connected {
    val home = Home(to.inside, to.fingerprint.takeIf { to.inside != null }, to.outside)
    val inside = to.inside?.let { probe(it, home.pin) }
    if (to.inside != null && inside == Answer.Irori) {
        return Connected.Yes(home, signIn(to.inside, home.pin, to.code))
    }
    // Away from home another machine can have the same address. The outside one still works.
    if (to.outside != null && answersOutside(to.outside)) {
        // Any answer will do to save the address, but only Irori is given the code: the address may
        // be mistyped, and a lock in front of the home has no use for it.
        val irori = probe(to.outside, null) == Answer.Irori
        return Connected.Yes(home, if (irori) signIn(to.outside, null, to.code) else null)
    }
    return if (inside is Answer.Stranger) Connected.Stranger else Connected.Unreachable
}
