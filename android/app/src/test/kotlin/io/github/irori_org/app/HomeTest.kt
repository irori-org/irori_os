package io.github.irori_org.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class HomeTest {
    private val inside = Address("192.168.1.20", 8480)
    private val outside = Address("home.example.com", 443)
    private val both = Home(inside, "AA", outside)
    private val stranger = Answer.Stranger("BB")

    @Test
    fun `the home address is used when Irori answers there`() {
        assertEquals(Next.Go(Place.INSIDE), choose(both, Answer.Irori, false))
    }

    @Test
    fun `anything else at the home address means the outside one`() {
        for (answer in listOf(Answer.Nobody, Answer.NotHttps, Answer.NotIrori, stranger, null)) {
            assertEquals(Next.Go(Place.OUTSIDE), choose(both, answer, false))
        }
    }

    @Test
    fun `with nowhere left to go it says why`() {
        assertEquals(Next.Unreachable, choose(both, Answer.Nobody, true))
        assertEquals(Next.Stranger, choose(both.copy(outside = null), stranger, false))
        assertEquals(Next.Unreachable, choose(Home(null, null, outside), null, true))
    }

    @Test
    fun `an open page leaves home only for an outside address that works`() {
        assertEquals(Place.OUTSIDE, move(Place.INSIDE, Answer.Nobody) { true })
        assertEquals(null, move(Place.INSIDE, Answer.Nobody) { false })
        assertEquals(null, move(Place.INSIDE, Answer.Irori) { error("not asked") })
        assertEquals(Place.INSIDE, move(Place.OUTSIDE, Answer.Irori) { error("not asked") })
        assertEquals(null, move(Place.OUTSIDE, stranger) { error("not asked") })
    }

    @Test
    fun `a question has one time limit, whatever is slow`() {
        val began = System.nanoTime()
        assertEquals("none", within(100, "none") { Thread.sleep(5_000); "late" })
        assertTrue((System.nanoTime() - began) / 1_000_000 < 2_000)
        assertEquals("yes", within(2_000, "none") { "yes" })
        assertEquals("none", within(2_000, "none") { error("broken") })
    }

    @Test
    fun `an untrusted certificate passes only at the home address and only if it is the one`() {
        assertTrue(both.accepts("https://192.168.1.20:8480/api/ws", "AA"))
        assertFalse(both.accepts("https://192.168.1.20:8480/", "BB"))
        assertFalse(both.accepts("https://192.168.1.20:8480/", null))
        assertFalse(both.accepts("https://192.168.1.20/", "AA"))
        assertFalse(both.accepts("https://home.example.com/", "AA"))
        assertFalse(both.copy(pin = null).accepts("https://192.168.1.20:8480/", null))
    }

    @Test
    fun `a proxy that lost Irori is not taken for Irori`() {
        for (status in listOf(502, 504, 521, 530)) assertTrue("$status", meansUnreachable(status))
        for (status in listOf(200, 401, 403, 404, 500, 503)) assertFalse("$status", meansUnreachable(status))
    }

    @Test
    fun `percent decoding leaves everything else as it is`() {
        assertArrayEquals("a\n+é%zz%4".toByteArray(), percentDecode("a%0A+%C3%A9%zz%4"))
    }

    @Test
    fun `the recovery key is saved under a name that says so`() {
        fun name(url: String) = DataUrl.parse(url)?.fileName
        assertEquals(
            "irori-recovery-key.txt",
            name("data:text/plain;charset=utf-8,Irori backup recovery key%0A%0AABCDE-FGHJK%0A"),
        )
        assertEquals("irori.txt", name("data:text/plain,something else"))
    }

    @Test
    fun `an extension's file keeps its name, without folders`() {
        fun name(url: String) = DataUrl.parse(url)?.fileName
        assertEquals("my areas, é.toml", name("data:application/octet-stream;name=my%20areas%2C%20%C3%A9.toml,x"))
        assertEquals("_.._.zshrc", name("data:application/octet-stream;name=..%2F..%2F.zshrc,x"))
        assertEquals("irori.txt", name("data:application/octet-stream;name=,x"))
    }

    @Test
    fun `a fingerprint is written as openssl writes it`() {
        assertEquals(
            "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD",
            fingerprint("abc".toByteArray()),
        )
    }
}
