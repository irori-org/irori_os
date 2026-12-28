package io.github.irori_org.app

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader

/**
 * The text of a QR code in a picture, or null if there is none. [light] is one byte for each
 * point, in rows of [stride] bytes. The last row may be shorter than that: cameras leave out
 * what follows the picture.
 */
fun readCode(light: ByteArray, stride: Int, width: Int, height: Int): String? {
    val whole = if (light.size < stride * height) light.copyOf(stride * height) else light
    return try {
        val source = PlanarYUVLuminanceSource(whole, stride, height, 0, 0, width, height, false)
        QRCodeReader().decode(
            BinaryBitmap(HybridBinarizer(source)),
            mapOf(DecodeHintType.TRY_HARDER to true),
        ).text
    } catch (_: ReaderException) {
        null
    } catch (_: RuntimeException) {
        // The decoder trips over some pictures. The next one is a moment away.
        null
    }
}
