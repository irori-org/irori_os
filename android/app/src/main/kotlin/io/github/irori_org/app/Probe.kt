package io.github.irori_org.app

import java.io.IOException
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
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

/**
 * Asks who is at [address], without a sign-in, and gives up after [timeoutMs]. Blocks: never call
 * it from the main thread.
 */
fun probe(address: Address, pin: String?, timeoutMs: Int): Answer =
    within(timeoutMs, Answer.Nobody) { ask(address, pin, timeoutMs) }

/**
 * Whether the way in from outside works. A lock in front of the home may answer with its own page,
 * so any answer will do, except a proxy's "I can't reach it". Blocks, as [probe] does.
 */
fun answersOutside(address: Address, timeoutMs: Int): Boolean = within(timeoutMs, false) {
    val connection = HomeTrust(null).open("${address.origin}/api/health")
    connection.connectTimeout = timeoutMs
    connection.readTimeout = timeoutMs
    try {
        !meansUnreachable(connection.responseCode)
    } catch (_: IOException) {
        false
    } finally {
        connection.disconnect()
    }
}

/**
 * Trades a scanned [code] for a sign-in at [address]. Answers the cookies that carry it, or null
 * if it was not taken: the code ran out, or a lock in front of the home wants its own sign-in.
 * Blocks, as [probe] does.
 */
fun signInWith(address: Address, pin: String?, code: String, timeoutMs: Int): List<String>? =
    within(timeoutMs, null) {
        val connection = HomeTrust(pin).open("${address.origin}/api/session/code")
        connection.connectTimeout = timeoutMs
        connection.readTimeout = timeoutMs
        try {
            connection.requestMethod = "POST"
            connection.doOutput = true
            connection.setRequestProperty("Content-Type", "application/json")
            connection.outputStream.use { it.write("""{"code":"$code"}""".toByteArray()) }
            if (connection.responseCode != 200) return@within null
            connection.headerFields
                .filterKeys { it.equals("Set-Cookie", ignoreCase = true) }
                .values.flatten()
                .filter { it.startsWith(SESSION) }
                .ifEmpty { null }
        } catch (_: IOException) {
            null
        } finally {
            connection.disconnect()
        }
    }

private const val SESSION = "irori_session="

private val asking = Executors.newCachedThreadPool { work ->
    Thread(work, "probe").apply { isDaemon = true }
}

/**
 * The connection's own limits don't cover looking up a name, and start again for each address a
 * name has. This one covers everything; a lookup that is still waiting ends by itself.
 */
fun <T> within(timeoutMs: Int, otherwise: T, work: () -> T): T {
    val answer = asking.submit(work)
    return try {
        answer.get(timeoutMs.toLong(), TimeUnit.MILLISECONDS)
    } catch (_: TimeoutException) {
        answer.cancel(true)
        otherwise
    } catch (_: ExecutionException) {
        otherwise
    } catch (_: InterruptedException) {
        // The screen that asked is gone.
        answer.cancel(true)
        otherwise
    }
}

private fun ask(address: Address, pin: String?, timeoutMs: Int): Answer {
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
