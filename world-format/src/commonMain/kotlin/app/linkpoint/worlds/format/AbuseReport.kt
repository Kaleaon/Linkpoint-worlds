package app.linkpoint.worlds.format

/** Whether an abuse report targets a listed world or an individual peer key. */
enum class ReportTargetType(
    val wireName: String,
) {
    WORLD("world"),
    PEER("peer"),
    ;

    companion object {
        fun parse(raw: String?): ReportTargetType =
            when (raw?.trim()?.lowercase()) {
                "world" -> WORLD
                "peer" -> PEER
                else -> throw IllegalArgumentException("invalid report targetType '$raw' (expected world|peer)")
            }
    }
}

/** Structured abuse report categories for directory operators and world hosts. */
enum class ReportCategory(
    val wireName: String,
) {
    HARASSMENT("harassment"),
    MISRATED_CONTENT("misrated_content"),
    MALICIOUS_ASSET("malicious_asset"),
    SPAM("spam"),
    OTHER("other"),
    ;

    companion object {
        fun parse(raw: String?): ReportCategory =
            when (raw?.trim()?.lowercase()) {
                "harassment" -> HARASSMENT
                "misrated_content" -> MISRATED_CONTENT
                "malicious_asset" -> MALICIOUS_ASSET
                "spam" -> SPAM
                "other" -> OTHER
                else -> throw IllegalArgumentException("invalid report category '$raw'")
            }
    }
}

/**
 * Unsigned abuse report payload. Signed with the reporter's Ed25519 key over
 * [canonicalSigningMessage] to produce a [SignedAbuseReport].
 */
data class AbuseReportPayload(
    val version: Int = 1,
    val reporterKey: String,
    val targetType: ReportTargetType,
    val targetId: String,
    val category: ReportCategory,
    val notes: String = "",
    val timestampMs: Long,
) {
    /**
     * Domain-separated canonical UTF-8 payload signed by both Kotlin and Rust clients.
     */
    fun canonicalSigningMessage(): String =
        "linkpoint-abuse-report-v$version\n$reporterKey\n${targetType.wireName}\n$targetId\n${category.wireName}\n$timestampMs\n$notes"

    fun validate(): List<String> {
        val errors = mutableListOf<String>()
        if (version != 1) errors += "unsupported report version $version"
        if (reporterKey.isBlank()) errors += "reporterKey must not be blank"
        if (targetId.isBlank()) errors += "targetId must not be blank"
        if (timestampMs <= 0L) errors += "timestampMs must be positive"
        return errors
    }
}

/**
 * Ed25519-signed abuse report submitted to a curated directory operator or world host.
 */
data class SignedAbuseReport(
    val payload: AbuseReportPayload,
    /** Base64url (unpadded) 64-byte Ed25519 signature over payload.canonicalSigningMessage(). */
    val signature: String,
) {
    fun toJson(): Json.Obj =
        jsonObj(
            "version" to payload.version.json(),
            "reporterKey" to payload.reporterKey.json(),
            "targetType" to payload.targetType.wireName.json(),
            "targetId" to payload.targetId.json(),
            "category" to payload.category.wireName.json(),
            "notes" to payload.notes.json(),
            "timestampMs" to payload.timestampMs.toDouble().json(),
            "signature" to signature.json(),
        )

    companion object {
        fun fromJson(root: Json): SignedAbuseReport {
            val o = root as? Json.Obj ?: throw IllegalArgumentException("signed report must be an object")
            val payload =
                AbuseReportPayload(
                    version = o.num("version")?.toInt() ?: 1,
                    reporterKey = o.str("reporterKey") ?: "",
                    targetType = ReportTargetType.parse(o.str("targetType")),
                    targetId = o.str("targetId") ?: "",
                    category = ReportCategory.parse(o.str("category")),
                    notes = o.str("notes") ?: "",
                    timestampMs = o.num("timestampMs")?.toLong() ?: 0L,
                )
            val signature = o.str("signature") ?: ""
            return SignedAbuseReport(payload, signature)
        }
    }
}

enum class ModerationStatus { PENDING_OPERATOR_REVIEW, ESCALATED, RESOLVED }

data class ModerationCase(
    val caseId: String,
    val report: SignedAbuseReport,
    val status: ModerationStatus = ModerationStatus.PENDING_OPERATOR_REVIEW,
)

/**
 * Curated directory moderation inbox (resolving DECISIONS.md Q5):
 * verifies Ed25519-signed reports and queues valid submissions for operator review.
 */
class CuratedDirectoryModerationQueue(
    private val verifier: (SignedAbuseReport) -> Boolean,
) {
    private val cases = mutableListOf<ModerationCase>()

    fun submit(report: SignedAbuseReport): ModerationCase {
        val errors = report.payload.validate()
        require(errors.isEmpty()) { "invalid abuse report: ${errors.joinToString("; ")}" }
        require(report.signature.isNotBlank()) { "abuse report signature is blank" }
        require(verifier(report)) { "abuse report Ed25519 signature verification failed" }
        val case =
            ModerationCase(
                caseId = "case-${cases.size + 1}",
                report = report,
                status = ModerationStatus.PENDING_OPERATOR_REVIEW,
            )
        cases += case
        return case
    }

    fun pendingCases(): List<ModerationCase> = cases.filter { it.status == ModerationStatus.PENDING_OPERATOR_REVIEW }

    fun allCases(): List<ModerationCase> = cases.toList()
}
