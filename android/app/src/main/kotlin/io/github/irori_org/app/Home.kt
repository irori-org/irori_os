package io.github.irori_org.app

import android.content.Context
import androidx.core.content.edit

/**
 * How the person's home is reached. [pin] is the fingerprint of the certificate they accepted for
 * the [inside] address; null when the phone trusts that certificate by itself.
 */
data class Home(val inside: Address?, val pin: String?, val outside: Address?) {

    val isSet get() = inside != null || outside != null

    fun at(place: Place): Address? = when (place) {
        Place.INSIDE -> inside
        Place.OUTSIDE -> outside
    }

    /** Which of the home's addresses [url] belongs to. */
    fun placeOf(url: String?): Place? = Place.entries.firstOrNull { at(it)?.owns(url) == true }

    /** Whether a certificate the phone does not trust is the one accepted for [url]. */
    fun accepts(url: String?, fingerprint: String?): Boolean =
        pin != null && fingerprint == pin && inside?.owns(url) == true

    /**
     * Whether the sign-ins kept for this home must go before [next] is used: they must not reach
     * whoever has an old address, or is behind a certificate that is new. Nor behind a first one,
     * which may be at the same host as the outside address.
     */
    fun mustForgetSignIns(next: Home): Boolean = isSet &&
        (inside != next.inside || pin != next.pin || (outside != null && outside != next.outside))

    companion object {
        fun load(context: Context): Home {
            val kept = kept(context)
            fun address(key: String) = kept.getString(key, null)?.let(Address::ofUrl)
            return Home(address(INSIDE), kept.getString(PIN, null), address(OUTSIDE))
        }

        fun save(context: Context, home: Home) = kept(context).edit {
            putString(INSIDE, home.inside?.origin)
            putString(PIN, home.pin)
            putString(OUTSIDE, home.outside?.origin)
        }

        private fun kept(context: Context) =
            context.getSharedPreferences("home", Context.MODE_PRIVATE)

        private const val INSIDE = "inside"
        private const val PIN = "inside_certificate"
        private const val OUTSIDE = "outside"
    }
}

enum class Place { INSIDE, OUTSIDE }

/**
 * Where to go next, given what answered at the home address ([inside], null when it wasn't asked
 * or there is none) and whether the outside address has just failed.
 */
fun choose(home: Home, inside: Answer?, outsideFailed: Boolean): Next = when {
    inside == Answer.Irori -> Next.Go(Place.INSIDE)
    home.outside != null && !outsideFailed -> Next.Go(Place.OUTSIDE)
    inside is Answer.Stranger -> Next.Stranger
    else -> Next.Unreachable
}

/**
 * Where a page that is open at [from] should move, or null to leave it alone. It leaves the home
 * address only for an outside one that works: with neither, the page itself waits for the
 * connection to return, and what the person was typing is still there.
 */
fun move(from: Place, inside: Answer, outsideAnswers: () -> Boolean): Place? = when (from) {
    Place.OUTSIDE -> Place.INSIDE.takeIf { inside == Answer.Irori }
    Place.INSIDE -> Place.OUTSIDE.takeIf { inside != Answer.Irori && outsideAnswers() }
}

sealed interface Next {
    data class Go(val place: Place) : Next
    data object Stranger : Next
    data object Unreachable : Next
}

/** What a proxy in front of Irori answers when it can't reach it (Cloudflare's are 520 to 530). */
fun meansUnreachable(status: Int): Boolean = status == 502 || status == 504 || status in 520..530
