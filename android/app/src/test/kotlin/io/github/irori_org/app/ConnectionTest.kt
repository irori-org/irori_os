package io.github.irori_org.app

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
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
            text.replace(print, "AB:CD"),
            text.replace(code, """x","y":"z"""),
            "Irori phone 1\n\n\n$print\n$code",
        )) assertNull(bad, Connection.parse(bad))
    }

    /** What [connect] does when these answer, and where it sent the code. */
    private fun use(
        to: Connection,
        atHome: Answer,
        away: Boolean,
        taken: Boolean = true,
        outsideIs: Answer = Answer.Irori,
    ): Pair<Connected, List<Address>> {
        val sent = mutableListOf<Address>()
        val result = connect(
            to,
            { address, pin ->
                assertEquals(print.takeIf { address == inside }, pin)
                if (address == inside) atHome else outsideIs
            },
            { address -> assertEquals(outside, address); away },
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
    fun `it signs in once, at the address that answers`() {
        val home = Home(inside, print, outside)
        assertEquals(Connected.Yes(home, cookies) to listOf(inside), use(both, Answer.Irori, true))
        assertEquals(Connected.Yes(home, cookies) to listOf(outside), use(both, Answer.Nobody, true))
        assertEquals(Connected.Yes(home, null) to listOf(inside), use(both, Answer.Irori, true, taken = false))
    }

    @Test
    fun `only Irori is given the code outside`() {
        val home = Home(inside, print, outside)
        for (other in listOf(Answer.NotIrori, Answer.Nobody, Answer.Stranger("CD"))) {
            assertEquals(
                Connected.Yes(home, null) to emptyList<Address>(),
                use(both, Answer.Nobody, true, outsideIs = other),
            )
        }
    }

    @Test
    fun `a machine with another certificate is sent nothing`() {
        val stranger = Answer.Stranger("CD")
        assertEquals(Connected.Stranger to emptyList<Address>(), use(both, stranger, false))
        assertEquals(listOf(outside), use(both, stranger, true).second)
        assertEquals(Connected.Unreachable to emptyList<Address>(), use(both, Answer.Nobody, false))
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
