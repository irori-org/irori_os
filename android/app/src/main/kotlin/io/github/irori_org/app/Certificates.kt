package io.github.irori_org.app

import android.annotation.SuppressLint
import java.net.URL
import java.security.KeyStore
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.HttpsURLConnection
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager

/** A certificate's SHA-256 fingerprint, written as `openssl x509 -fingerprint -sha256` does. */
fun fingerprint(certificate: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(certificate)
        .joinToString(":") { "%02X".format(it) }

/**
 * Trusts what the phone trusts, and also exactly one more certificate: the one the person
 * accepted for their home, [pin].
 */
@SuppressLint("CustomX509TrustManager") // Adds one known certificate; the platform judges the rest.
class HomeTrust(private val pin: String?) : X509TrustManager {

    /** The fingerprint of the certificate the server showed, trusted or not. */
    @Volatile
    var seen: String? = null
        private set

    private val platform: X509TrustManager =
        TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
            .apply { init(null as KeyStore?) }
            .trustManagers.filterIsInstance<X509TrustManager>().first()

    private val pinned get() = pin != null && seen == pin

    override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
        seen = fingerprint(chain[0].encoded)
        if (!pinned) platform.checkServerTrusted(chain, authType)
    }

    override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String): Unit =
        throw CertificateException("this app is never a server")

    override fun getAcceptedIssuers(): Array<X509Certificate> = platform.acceptedIssuers

    /** A connection that sends nothing until the certificate has passed. */
    fun open(url: String): HttpsURLConnection {
        val connection = URL(url).openConnection() as HttpsURLConnection
        val context = SSLContext.getInstance("TLS")
        context.init(null, arrayOf(this), null)
        connection.sslSocketFactory = context.socketFactory
        // The certificate Irori makes for itself doesn't name the machine's address on the
        // network. When it is the exact one the person accepted, the name adds nothing.
        val usual = HttpsURLConnection.getDefaultHostnameVerifier()
        connection.setHostnameVerifier { host, session -> pinned || usual.verify(host, session) }
        connection.instanceFollowRedirects = false
        connection.useCaches = false
        return connection
    }
}
