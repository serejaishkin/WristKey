package com.wristkey.net

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.util.Base64
import android.util.Log
import org.json.JSONObject
import java.io.DataInputStream
import java.io.InputStream
import java.io.OutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.security.KeyStore
import java.security.MessageDigest
import java.security.Principal
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.cert.X509Certificate
import java.util.UUID
import javax.net.ssl.SSLContext
import javax.net.ssl.X509ExtendedTrustManager
import javax.net.ssl.X509KeyManager

/**
 * Watch-side client for the PC's Wi-Fi (mutual TLS, pinned) and Bluetooth-classic (RFCOMM) links.
 * Protocol = desktop/crates/core/src/transport.rs: 4-byte big-endian length + UTF-8 JSON, <= 64 KiB.
 * Idea and framing derived from Portal-Windows / Portal-Android (GPL-3.0, see NOTICE-PORTAL.md).
 *
 * The PC sends `challenge` (24 bytes [+ flags]); the watch answers with base64(sig64 || user_present).
 * Trust comes from the ECDSA signature the PC verifies, plus (Wi-Fi) the pinned certificate hashes.
 * UNBUILT on a device: written without an Android toolchain, expect compile fixes.
 */
object LinkClient {
    private const val TAG = "LinkClient"
    private const val MAX_FRAME = 64 * 1024
    val RFCOMM_UUID: UUID = UUID.fromString("b7a3f0d2-5c1e-4c8a-9f3b-77a1c2d4e6f8")

    /** Where to connect. */
    sealed class Target {
        data class Wifi(val host: String, val port: Int, val pcFingerprintHex: String) : Target()
        data class Rfcomm(val address: String) : Target()
    }

    /** How a challenge is answered; one per request. */
    interface Reply {
        fun sign(signaturePlusPresent: ByteArray)
        fun reject(reason: String)
    }

    interface Listener {
        /** Called on the link thread. Must answer through [reply] (possibly later). */
        fun onChallenge(challenge: ByteArray, reply: Reply)
        fun onCancel() {}
        fun onState(connected: Boolean, label: String) {}
    }

    class Handle internal constructor(private val thread: Thread) {
        @Volatile internal var stop = false
        @Volatile internal var socket: java.io.Closeable? = null
        fun close() { stop = true; try { socket?.close() } catch (_: Exception) {}; thread.interrupt() }
    }

    /** Connect forever (exponential backoff 1..30 s) until [Handle.close]. */
    fun start(target: Target, clientKeyAlias: String, listener: Listener): Handle {
        lateinit var handle: Handle
        val t = Thread({
            var backoff = 1000L
            while (!handle.stop) {
                try {
                    val (sock, input, output, label) = open(target, clientKeyAlias)
                    handle.socket = sock
                    backoff = 1000L
                    listener.onState(true, label)
                    try { serve(input, output, listener) } finally {
                        listener.onState(false, label)
                        try { sock.close() } catch (_: Exception) {}
                    }
                } catch (e: Exception) {
                    if (!handle.stop) Log.w(TAG, "link failed: ${e.message}")
                }
                if (handle.stop) break
                try { Thread.sleep(backoff) } catch (_: InterruptedException) { break }
                backoff = (backoff * 2).coerceAtMost(30_000L)
            }
        }, "wristkey-link")
        handle = Handle(t)
        t.isDaemon = true
        t.start()
        return handle
    }

    private data class Opened(val sock: java.io.Closeable, val input: InputStream, val output: OutputStream, val label: String)

    @SuppressLint("MissingPermission")
    private fun open(target: Target, alias: String): Opened = when (target) {
        is Target.Wifi -> {
            val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            val chain = ks.getCertificateChain(alias) ?: throw IllegalStateException("no watch key")
            val key = ks.getKey(alias, null) as PrivateKey
            val km = object : X509KeyManager {
                override fun getClientAliases(t: String?, i: Array<Principal>?) = arrayOf(alias)
                override fun chooseClientAlias(t: Array<String>?, i: Array<Principal>?, s: Socket?) = alias
                override fun getServerAliases(t: String?, i: Array<Principal>?): Array<String>? = null
                override fun chooseServerAlias(t: String?, i: Array<Principal>?, s: Socket?): String? = null
                override fun getCertificateChain(a: String?) = chain.map { it as X509Certificate }.toTypedArray()
                override fun getPrivateKey(a: String?) = key
            }
            val want = target.pcFingerprintHex.lowercase()
            val tm = object : X509ExtendedTrustManager() {
                private fun check(c: Array<X509Certificate>) {
                    val fp = MessageDigest.getInstance("SHA-256").digest(c[0].encoded).joinToString("") { "%02x".format(it) }
                    if (fp != want) throw java.security.cert.CertificateException("PC certificate does not match the pinned fingerprint")
                }
                override fun checkServerTrusted(c: Array<X509Certificate>, a: String?) = check(c)
                override fun checkServerTrusted(c: Array<X509Certificate>, a: String?, s: Socket?) = check(c)
                override fun checkServerTrusted(c: Array<X509Certificate>, a: String?, e: javax.net.ssl.SSLEngine?) = check(c)
                override fun checkClientTrusted(c: Array<X509Certificate>, a: String?) = throw java.security.cert.CertificateException()
                override fun checkClientTrusted(c: Array<X509Certificate>, a: String?, s: Socket?) = throw java.security.cert.CertificateException()
                override fun checkClientTrusted(c: Array<X509Certificate>, a: String?, e: javax.net.ssl.SSLEngine?) = throw java.security.cert.CertificateException()
                override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
            }
            val ctx = SSLContext.getInstance("TLS").apply { init(arrayOf(km), arrayOf(tm), SecureRandom()) }
            val plain = Socket().apply { connect(InetSocketAddress(target.host, target.port), 5000); tcpNoDelay = true }
            val ssl = ctx.socketFactory.createSocket(plain, target.host, target.port, true) as javax.net.ssl.SSLSocket
            ssl.startHandshake()
            Opened(ssl, ssl.inputStream, ssl.outputStream, "wifi")
        }
        is Target.Rfcomm -> {
            val adapter = BluetoothAdapter.getDefaultAdapter() ?: throw IllegalStateException("no Bluetooth")
            val dev = adapter.getRemoteDevice(target.address)
            adapter.cancelDiscovery()
            val s = dev.createRfcommSocketToServiceRecord(RFCOMM_UUID)
            s.connect()
            Opened(s, s.inputStream, s.outputStream, "bluetooth")
        }
    }

    private fun serve(input: InputStream, output: OutputStream, listener: Listener) {
        val din = DataInputStream(input)
        val lock = Any()
        fun send(o: JSONObject) {
            val body = o.toString().toByteArray(Charsets.UTF_8)
            val frame = ByteArray(4 + body.size)
            frame[0] = (body.size ushr 24).toByte(); frame[1] = (body.size ushr 16).toByte()
            frame[2] = (body.size ushr 8).toByte(); frame[3] = body.size.toByte()
            System.arraycopy(body, 0, frame, 4, body.size)
            synchronized(lock) { output.write(frame); output.flush() }
        }
        while (true) {
            val len = din.readInt()
            if (len < 0 || len > MAX_FRAME) throw java.io.IOException("bad frame length $len")
            val buf = ByteArray(len); din.readFully(buf)
            val msg = JSONObject(String(buf, Charsets.UTF_8))
            when (msg.optString("type")) {
                "challenge" -> {
                    val id = msg.getString("request_id")
                    val challenge = Base64.decode(msg.getString("challenge_b64"), Base64.DEFAULT)
                    listener.onChallenge(challenge, object : Reply {
                        override fun sign(signaturePlusPresent: ByteArray) {
                            try {
                                send(JSONObject().put("type", "response").put("request_id", id)
                                    .put("signature_b64", Base64.encodeToString(signaturePlusPresent, Base64.NO_WRAP)))
                            } catch (e: Exception) { Log.w(TAG, "send response failed", e) }
                        }
                        override fun reject(reason: String) {
                            try { send(JSONObject().put("type", "reject").put("request_id", id).put("reason", reason)) }
                            catch (e: Exception) { Log.w(TAG, "send reject failed", e) }
                        }
                    })
                }
                "cancel" -> listener.onCancel()
                "ping" -> send(JSONObject().put("type", "pong").put("seq", msg.optLong("seq")))
                else -> {} // state hints etc.
            }
        }
    }
}
