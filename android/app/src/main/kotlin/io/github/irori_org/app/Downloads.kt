package io.github.irori_org.app

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.util.Base64
import java.io.IOException
import java.io.OutputStream

/** Saves what the page offers to download in the phone's Downloads. These block. */
class Downloads(private val context: Context) {

    /** A file of the home's, fetched with the page's own sign-in ([cookie]). */
    fun fetch(url: String, name: String, mime: String?, pin: String?, cookie: String?) {
        val connection = HomeTrust(pin).open(url)
        connection.connectTimeout = TIMEOUT_MS
        connection.readTimeout = TIMEOUT_MS
        if (cookie != null) connection.setRequestProperty("Cookie", cookie)
        try {
            if (connection.responseCode != 200) throw IOException("${connection.responseCode}")
            connection.inputStream.use { from -> save(name, mime) { from.copyTo(it) } }
        } finally {
            connection.disconnect()
        }
    }

    /** A file the page made itself, whole in its `data:` address. */
    fun keep(data: DataUrl, name: String) = save(name, data.mime) { it.write(data.bytes) }

    private fun save(name: String, mime: String?, write: (OutputStream) -> Unit) {
        val files = context.contentResolver
        val about = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, mime ?: "application/octet-stream")
            put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val file: Uri = files.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, about)
            ?: throw IOException("no place to save")
        try {
            (files.openOutputStream(file) ?: throw IOException("cannot write")).use(write)
            val done = ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }
            files.update(file, done, null, null)
        } catch (error: Exception) {
            // Half a backup must not look like a whole one.
            files.delete(file, null, null)
            throw error
        }
    }

    private companion object {
        const val TIMEOUT_MS = 30_000
    }
}

class DataUrl(val mime: String, val bytes: ByteArray, private val name: String? = null) {
    /**
     * WebView does not pass on the name the page gives a file. An extension's file has it in its
     * address, as `name=` (`app_frame.rs` in `irori-ui`). The recovery key is told by its first
     * line (`backups.rs` there), because people must find it again years later.
     */
    val fileName: String
        get() = name ?: if (String(bytes).startsWith(RECOVERY_KEY)) "irori-recovery-key.txt" else "irori.txt"

    companion object {
        private const val RECOVERY_KEY = "Irori backup recovery key\n"

        fun parse(url: String): DataUrl? {
            if (!url.startsWith("data:", ignoreCase = true)) return null
            val comma = url.indexOf(',')
            if (comma < 0) return null
            val about = url.substring("data:".length, comma).split(';')
            val body = url.substring(comma + 1)
            val bytes = if (about.last().equals("base64", ignoreCase = true)) {
                try {
                    Base64.decode(percentDecode(body), Base64.DEFAULT)
                } catch (_: IllegalArgumentException) {
                    return null
                }
            } else {
                percentDecode(body)
            }
            val name = about.firstOrNull { it.startsWith("name=") }
                ?.let { String(percentDecode(it.removePrefix("name="))) }
                ?.replace(Regex("[/\\\\\\p{Cntrl}]"), "_")
                ?.trimStart('.')
                ?.ifBlank { null }
            return DataUrl(about.first().ifEmpty { "text/plain" }, bytes, name)
        }
    }
}

/** Percent-decoding alone: `URLDecoder` would also turn a `+` into a space. */
fun percentDecode(text: String): ByteArray {
    val from = text.toByteArray()
    val out = java.io.ByteArrayOutputStream(from.size)
    var at = 0
    while (at < from.size) {
        val high = if (from[at] == '%'.code.toByte()) from.hex(at + 1) else -1
        val low = if (high >= 0) from.hex(at + 2) else -1
        if (low >= 0) {
            out.write(high * 16 + low)
            at += 3
        } else {
            out.write(from[at].toInt())
            at += 1
        }
    }
    return out.toByteArray()
}

private fun ByteArray.hex(at: Int): Int =
    if (at < size) Character.digit(this[at].toInt().toChar(), 16) else -1
