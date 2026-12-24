package io.github.irori_org.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AddressTest {
    private fun good(typed: String) = (Address.parse(typed) as Address.Parsed.Good).address.origin

    @Test
    fun `what a person types becomes an https origin`() {
        assertEquals("https://192.168.1.20:8480", good(" 192.168.1.20:8480 "))
        assertEquals("https://home.example.com", good("Home.Example.com"))
        assertEquals("https://home.example.com", good("https://home.example.com:443/devices?a=1"))
        assertEquals("https://[fd00::1]:8480", good("[fd00::1]:8480"))
    }

    @Test
    fun `names that are not plain letters work as they do in a browser`() {
        assertEquals("https://irori_pi.lan:8480", good("irori_pi.lan:8480"))
        assertTrue(Address("xn--bro-hoa.example", 443).owns("https://xn--bro-hoa.example/devices"))
        assertEquals("https://irori", good("irori"))
    }

    @Test
    fun `an IPv6 address is kept in the short form WebView uses`() {
        for ((typed, kept) in mapOf(
            "0:0:0:0:0:0:0:1" to "::1",
            "::" to "::",
            "FD00:0:0:0:0:0:0:0" to "fd00::",
            "fd00:0db8::0001" to "fd00:db8::1",
            "1:0:0:2:0:0:0:3" to "1:0:0:2::3",
            "1:0:0:2:3:0:0:4" to "1::2:3:0:0:4",
            "1:0:2:3:4:5:6:7" to "1:0:2:3:4:5:6:7",
            "1::2:3:4:5:6:7" to "1:0:2:3:4:5:6:7",
            "::ffff:192.168.1.20" to "::ffff:c0a8:114",
        )) assertEquals(typed, "https://[$kept]:8480", good("[$typed]:8480"))
        assertTrue(Address("[::1]", 8480).owns("https://[0:0:0:0:0:0:0:1]:8480/devices"))
        for (bad in listOf(
            "1", "1:2:3:4:5:6:7", "1:2:3:4:5:6:7:8:9", "1::2::3", ":::1", ":1", "1:", "12345::",
            "1:2:3:4::5:6:7:8", "1.2.3.4::", "::1.2.3.4:5", "::1.2.3", "::1.2.3.256", "",
        )) assertEquals(bad, Address.Parsed.Invalid, Address.parse("[$bad]"))
    }

    @Test
    fun `a number that WebView would rewrite is refused`() {
        for (bad in listOf("192.168.1.020", "192.168.1", "192.168.1.256", "3232235796", "0xc0.168.1.20", "192.168.1.20.", "a.1")) {
            assertEquals(bad, Address.Parsed.Invalid, Address.parse(bad))
        }
        assertEquals("https://pi4.lan", good("pi4.lan"))
        assertEquals("https://1a.lan", good("1a.lan"))
    }

    @Test
    fun `plain http and nonsense are refused`() {
        assertEquals(Address.Parsed.NotHttps, Address.parse("HTTP://192.168.1.20:8480"))
        assertEquals(Address.Parsed.Empty, Address.parse("  "))
        for (bad in listOf("ftp://x", "a b", "home.example.com:99999", "x:0", "https://", "me@home", "a..b", "h:", "h:80:80", "[fd00::1")) {
            assertEquals(bad, Address.Parsed.Invalid, Address.parse(bad))
        }
    }

    @Test
    fun `an address owns its own pages only`() {
        val home = Address("home.example.com", 443)
        assertTrue(home.owns("https://home.example.com/devices"))
        assertTrue(home.owns("https://home.example.com:443?x"))
        for (other in listOf(
            "http://home.example.com/",
            "https://home.example.com:8480/",
            "https://home.example.com.evil.test/",
            "https://home.example.com@evil.test/",
            "https://evil.test\\@home.example.com/",
            "https://evil.test/https://home.example.com/",
            "null",
            null,
        )) {
            assertFalse("$other", home.owns(other))
        }
    }

    @Test
    fun `the path is kept when the address changes`() {
        assertEquals("/a/b?c=d e#f", Address.pathOf("https://h:1/a/b?c=d e#f"))
        assertEquals("/", Address.pathOf("https://h"))
        assertEquals("/?q", Address.pathOf("https://h?q"))
        assertNull(Address.ofUrl("about:blank"))
    }
}
