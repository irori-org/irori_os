package io.github.irori_org.app

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ConnectionTest {
    private val print = List(32) { "AB" }.joinToString(":")
    private val code = "0f".repeat(32)
    private val inside = Address("192.168.1.20", 8480)
    private val outside = Address("home.example.com", 443)
    private val both = Connection(inside, outside, print, code)
    private val text = "Irori phone 1\n192.168.1.20:8480\nhome.example.com\n$print\n$code"
    private val cookies = listOf("irori_session=1")

    @Test
    fun `a code says where the home is and how to know it`() {
        assertEquals(both, Connection.parse(text))
        assertEquals(both, Connection.parse("$text\nsomething a later Irori adds"))
        assertEquals(
            Connection(null, outside, null, code),
            Connection.parse("Irori phone 1\n\nhome.example.com\n\n$code"),
        )
    }

    @Test
    fun `any other code is not taken`() {
        for (bad in listOf(
            "",
            "https://example.com",
            text.replace("phone 1", "phone 2"),
            text.removeSuffix("\n$code"),
            text.replace("home.example.com", "http://home.example.com"),
            text.replace("home.example.com", "192.168.1.20:8480"),
            // One host at both addresses, where a sign-in at one is sent to the other.
            text.replace("home.example.com", "192.168.1.20"),
            text.replace("192.168.1.20:8480", "HOME.example.com.:8480"),
            text.replace(print, "AB:CD"),
            text.replace(code, """x","y":"z"""),
            "Irori phone 1\n\n\n$print\n$code",
        )) assertNull(bad, Connection.parse(bad))
    }

    /** What [connect] does when these answer, and where it sent the code. */
    private fun use(
        atHome: Answer,
        away: Answer,
        taken: Boolean = true,
    ): Pair<Connected, List<Address>> {
        val sent = mutableListOf<Address>()
        val result = connect(
            both,
            { address, pin ->
                assertEquals(print.takeIf { address == inside }, pin)
                if (address == inside) atHome else away
            },
            { address, pin, given ->
                assertEquals(code, given)
                assertEquals(print.takeIf { address == inside }, pin)
                sent += address
                cookies.takeIf { taken }
            },
        )
        return result to sent
    }

    @Test
    fun `it signs in once, at the address where Irori answers`() {
        val home = Home(inside, print, outside)
        val signedIn = Connected.Yes(home, cookies, listOf(inside, outside))
        assertEquals(signedIn to listOf(inside), use(Answer.Irori, Answer.Irori))
        assertEquals(signedIn to listOf(outside), use(Answer.Nobody, Answer.Irori))
    }

    @Test
    fun `an outside address where Irori does not answer is saved without the sign-in`() {
        val home = Home(inside, print, outside)
        for (other in listOf(Answer.NotIrori, Answer.Nobody, Answer.Stranger("CD"))) {
            assertEquals(
                Connected.Yes(home, cookies, listOf(inside)) to listOf(inside),
                use(Answer.Irori, other),
            )
        }
    }

    @Test
    fun `a code that Irori does not take leaves nothing to save`() {
        assertEquals(Connected.Refused to listOf(inside), use(Answer.Irori, Answer.Irori, taken = false))
        assertEquals(Connected.Refused to listOf(outside), use(Answer.Nobody, Answer.Irori, taken = false))
    }

    @Test
    fun `only Irori is given the code`() {
        val stranger = Answer.Stranger("CD")
        for (other in listOf(Answer.NotIrori, Answer.NotHttps, Answer.Nobody, stranger)) {
            assertEquals(Connected.Unreachable to emptyList<Address>(), use(Answer.Nobody, other))
            assertEquals(Connected.Stranger to emptyList<Address>(), use(stranger, other))
        }
        assertEquals(listOf(outside), use(stranger, Answer.Irori).second)
    }

    @Test
    fun `sign-ins go when a home address or its certificate is new, a first one too`() {
        val other = "CD"
        val away = Home(null, null, outside)
        val whole = Home(inside, print, outside)
        assertTrue(away.mustForgetSignIns(Home(Address(outside.host, 8480), other, outside)))
        assertTrue(whole.mustForgetSignIns(whole.copy(pin = other)))
        assertTrue(whole.mustForgetSignIns(whole.copy(inside = Address("192.168.1.21", 8480))))
        assertTrue(whole.mustForgetSignIns(whole.copy(outside = null)))
        assertFalse(whole.mustForgetSignIns(whole))
        assertFalse(whole.copy(outside = null).mustForgetSignIns(whole))
        assertFalse(Home(null, null, null).mustForgetSignIns(whole))
    }

    @Test
    fun `a QR code is read from a camera's picture`() {
        val (width, height, stride) = Triple(640, 480, 704)
        val drawn = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 400, 400)
        // Rows wider than the picture, and a last one that ends with it.
        val light = ByteArray(stride * (height - 1) + width) { at ->
            val (x, y) = at % stride - 120 to at / stride - 40
            val dark = x in 0 until 400 && y in 0 until 400 && drawn[x, y]
            (if (dark) 30 else 220).toByte()
        }
        assertEquals(text, readCode(light, stride, width, height))
        assertNull(readCode(ByteArray(light.size) { 120 }, stride, width, height))
        // A picture the decoder itself refuses is one without a code, not the end of the app.
        assertNull(readCode(light, width - 1, width, height))
    }
}
