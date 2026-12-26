package app.linkpoint.worlds.format

import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.PrivateKey
import java.security.PublicKey
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.util.Base64

/**
 * Zero-dependency Ed25519 signer/verifier for [SignedAbuseReport] using JDK 21 JCA.
 * Public keys are formatted as "ed25519:<base64url-raw-32-bytes>".
 */
object Ed25519ReportSigner {
    private val b64Enc = Base64.getUrlEncoder().withoutPadding()
    private val b64Dec = Base64.getUrlDecoder()

    // ASN.1 SubjectPublicKeyInfo prefix for a 32-byte Ed25519 public key (RFC 8410).
    private val ED25519_SPKI_PREFIX =
        byteArrayOf(
            0x30,
            0x2a,
            0x30,
            0x05,
            0x06,
            0x03,
            0x2b,
            0x65,
            0x70,
            0x03,
            0x21,
            0x00,
        )

    fun generateKeyPair(): KeyPair = KeyPairGenerator.getInstance("Ed25519").generateKeyPair()

    fun formatPublicKey(publicKey: PublicKey): String {
        val spki = publicKey.encoded
        require(spki.size == ED25519_SPKI_PREFIX.size + 32) {
            "unexpected Ed25519 SPKI length ${spki.size}"
        }
        val raw = spki.copyOfRange(ED25519_SPKI_PREFIX.size, spki.size)
        return "ed25519:${b64Enc.encodeToString(raw)}"
    }

    fun parsePublicKey(formatted: String): PublicKey {
        require(formatted.startsWith("ed25519:")) { "reporterKey must start with 'ed25519:'" }
        val raw = b64Dec.decode(formatted.removePrefix("ed25519:"))
        require(raw.size == 32) { "Ed25519 public key must be 32 bytes, was ${raw.size}" }
        val spki = ED25519_SPKI_PREFIX + raw
        return KeyFactory.getInstance("Ed25519").generatePublic(X509EncodedKeySpec(spki))
    }

    fun sign(
        privateKey: PrivateKey,
        publicKey: PublicKey,
        targetType: ReportTargetType,
        targetId: String,
        category: ReportCategory,
        notes: String,
        timestampMs: Long,
    ): SignedAbuseReport {
        val payload =
            AbuseReportPayload(
                version = 1,
                reporterKey = formatPublicKey(publicKey),
                targetType = targetType,
                targetId = targetId,
                category = category,
                notes = notes,
                timestampMs = timestampMs,
            )
        val sig = Signature.getInstance("Ed25519")
        sig.initSign(privateKey)
        sig.update(payload.canonicalSigningMessage().toByteArray(Charsets.UTF_8))
        val sigBytes = sig.sign()
        return SignedAbuseReport(payload, b64Enc.encodeToString(sigBytes))
    }

    fun verify(report: SignedAbuseReport): Boolean =
        try {
            val pub = parsePublicKey(report.payload.reporterKey)
            val sigBytes = b64Dec.decode(report.signature)
            val sig = Signature.getInstance("Ed25519")
            sig.initVerify(pub)
            sig.update(report.payload.canonicalSigningMessage().toByteArray(Charsets.UTF_8))
            sig.verify(sigBytes)
        } catch (_: Exception) {
            false
        }
}
