package io.github.irori_org.app

import java.io.IOException
import javax.net.ssl.SSLException
import org.json.JSONException
import org.json.JSONObject

/** What answered at the home address. */
sealed interface Answer {
    /** Irori, behind a certificate that is trusted or is the one that was accepted. */
    data object Irori : Answer
    /** Somebody, behind a certificate nobody vouched for. It was sent nothing. */
    data class Stranger(val fingerprint: String) : Answer
    data object NotHttps : Answer
    data object NotIrori : Answer
    data object Nobody : Answer
}

/** Asks who is at [address], without a sign-in. Blocks: never call it from the main thread. */
fun probe(address: Address, pin: String?, timeoutMs: Int): Answer {
    val trust = HomeTrust(pin)
    val connection = trust.open("${address.origin}/api/health")
    connection.connectTimeout = timeoutMs
    connection.readTimeout = timeoutMs
    return try {
        if (connection.responseCode != 200) return Answer.NotIrori
        val body = connection.inputStream.use { String(it.readNBytesUpTo(MAX_BODY)) }
        if (isIrori(body)) Answer.Irori else Answer.NotIrori
    } catch (_: SSLException) {
        val seen = trust.seen
        if (seen != null && seen != pin) Answer.Stranger(seen) else Answer.NotHttps
    } catch (_: IOException) {
        Answer.Nobody
    } finally {
        connection.disconnect()
    }
}

private fun isIrori(body: String): Boolean = try {
    val health = JSONObject(body)
    health.has("status") && health.has("boot_id")
} catch (_: JSONException) {
    false
}

private const val MAX_BODY = 64 * 1024

/** `InputStream.readNBytes` arrived only in Android 13. */
private fun java.io.InputStream.readNBytesUpTo(most: Int): ByteArray {
    val out = java.io.ByteArrayOutputStream()
    val buffer = ByteArray(8 * 1024)
    while (out.size() < most) {
        val read = read(buffer, 0, minOf(buffer.size, most - out.size()))
        if (read < 0) break
        out.write(buffer, 0, read)
    }
    return out.toByteArray()
}
