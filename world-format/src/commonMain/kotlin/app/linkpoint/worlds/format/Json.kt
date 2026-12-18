package app.linkpoint.worlds.format

import kotlin.jvm.JvmOverloads

/**
 * Minimal JSON value model + parser + writer, pure common Kotlin.
 *
 * world-format deliberately has zero external dependencies so it can be
 * vendored into any shell (and later become a real KMP module) without
 * dragging a serialization runtime along. This is enough JSON for
 * world.json / scene.json: objects, arrays, strings, numbers, booleans,
 * null. Numbers are kept as Double plus their raw text is not preserved;
 * integral values within Double's exact range round-trip exactly, which
 * covers seeds up to 2^53 — manifold seeds are therefore stored as
 * strings in the manifest (see Manifest.kt).
 */
sealed class Json {
    data class Obj(
        val fields: LinkedHashMap<String, Json>,
    ) : Json() {
        operator fun get(key: String): Json? = fields[key]

        fun str(key: String): String? = (fields[key] as? Str)?.value

        fun num(key: String): Double? = (fields[key] as? Num)?.value

        fun bool(key: String): Boolean? = (fields[key] as? Bool)?.value

        fun obj(key: String): Obj? = fields[key] as? Obj

        fun arr(key: String): List<Json> = (fields[key] as? Arr)?.items ?: emptyList()
    }

    data class Arr(
        val items: List<Json>,
    ) : Json()

    data class Str(
        val value: String,
    ) : Json()

    data class Num(
        val value: Double,
    ) : Json()

    data class Bool(
        val value: Boolean,
    ) : Json()

    object Null : Json() {
        override fun toString(): String = "null"
    }

    @JvmOverloads
    fun render(
        indent: Int = 0,
        maxDepth: Int = DEFAULT_MAX_DEPTH,
    ): String {
        require(maxDepth > 0) { "maxDepth must be positive: $maxDepth" }
        val sb = StringBuilder()
        write(sb, indent, depth = 0, maxDepth = maxDepth)
        return sb.toString()
    }

    private fun write(
        sb: StringBuilder,
        indent: Int,
        depth: Int,
        maxDepth: Int,
    ) {
        when (this) {
            is Obj -> {
                if (depth >= maxDepth) {
                    throw IllegalArgumentException("JSON nesting depth exceeds maximum of $maxDepth")
                }
                if (fields.isEmpty()) {
                    sb.append("{}")
                    return
                }
                sb.append("{\n")
                val pad = "  ".repeat(indent + 1)
                var first = true
                for ((k, v) in fields) {
                    if (!first) sb.append(",\n")
                    first = false
                    sb.append(pad).append(quote(k)).append(": ")
                    v.write(sb, indent + 1, depth + 1, maxDepth)
                }
                sb.append("\n").append("  ".repeat(indent)).append("}")
            }

            is Arr -> {
                if (depth >= maxDepth) {
                    throw IllegalArgumentException("JSON nesting depth exceeds maximum of $maxDepth")
                }
                if (items.isEmpty()) {
                    sb.append("[]")
                    return
                }
                // Short numeric arrays (vectors) stay on one line.
                if (items.all { it is Num } && items.size <= 4) {
                    sb.append(items.joinToString(", ", "[", "]") { numText(it as Num) })
                    return
                }
                sb.append("[\n")
                val pad = "  ".repeat(indent + 1)
                items.forEachIndexed { i, v ->
                    if (i > 0) sb.append(",\n")
                    sb.append(pad)
                    v.write(sb, indent + 1, depth + 1, maxDepth)
                }
                sb.append("\n").append("  ".repeat(indent)).append("]")
            }

            is Str -> {
                sb.append(quote(value))
            }

            is Num -> {
                sb.append(numText(this))
            }

            is Bool -> {
                sb.append(if (value) "true" else "false")
            }

            Null -> {
                sb.append("null")
            }
        }
    }

    companion object {
        const val DEFAULT_MAX_DEPTH = 128

        @JvmOverloads
        fun parse(
            text: String,
            maxDepth: Int = DEFAULT_MAX_DEPTH,
        ): Json {
            require(maxDepth >= 1) { "maxDepth must be >= 1, was $maxDepth" }
            val p = Parser(text, maxDepth)
            p.ws()
            val v = p.value()
            p.ws()
            require(p.atEnd()) { "trailing characters after JSON value at ${p.pos}" }
            return v
        }

        internal fun numText(n: Num): String {
            val v = n.value
            require(v.isFinite()) { "JSON number must be finite, was $v" }
            return if (v == v.toLong().toDouble() && v in -9.0e15..9.0e15) {
                v.toLong().toString()
            } else {
                v.toString()
            }
        }

        internal fun quote(s: String): String {
            val sb = StringBuilder("\"")
            for (c in s) {
                when (c) {
                    '"' -> sb.append("\\\"")
                    '\\' -> sb.append("\\\\")
                    '\n' -> sb.append("\\n")
                    '\r' -> sb.append("\\r")
                    '\t' -> sb.append("\\t")
                    else -> if (c.code < 0x20) sb.append("\\u").append(c.code.toString(16).padStart(4, '0')) else sb.append(c)
                }
            }
            return sb.append('"').toString()
        }
    }

    private class Parser(
        private val s: String,
        private val maxDepth: Int = DEFAULT_MAX_DEPTH,
    ) {
        var pos = 0
        private var depth = 0

        fun atEnd() = pos >= s.length

        fun ws() {
            while (pos < s.length && s[pos] in " \t\r\n") pos++
        }

        private fun fail(msg: String): Nothing = throw IllegalArgumentException("$msg at $pos")

        fun value(): Json {
            if (atEnd()) fail("unexpected end of JSON")
            return when (s[pos]) {
                '{' -> {
                    obj()
                }

                '[' -> {
                    arr()
                }

                '"' -> {
                    Str(string())
                }

                't' -> {
                    expect("true")
                    Bool(true)
                }

                'f' -> {
                    expect("false")
                    Bool(false)
                }

                'n' -> {
                    expect("null")
                    Null
                }

                else -> {
                    number()
                }
            }
        }

        private fun expect(lit: String) {
            if (!s.startsWith(lit, pos)) fail("expected $lit")
            pos += lit.length
        }

        private fun obj(): Obj {
            if (depth >= maxDepth) fail("maximum nesting depth ($maxDepth) exceeded")
            depth++
            try {
                pos++ // {
                val map = LinkedHashMap<String, Json>()
                ws()
                if (!atEnd() && s[pos] == '}') {
                    pos++
                    return Obj(map)
                }
                while (true) {
                    ws()
                    if (atEnd() || s[pos] != '"') fail("expected object key")
                    val key = string()
                    ws()
                    if (atEnd() || s[pos] != ':') fail("expected ':'")
                    pos++
                    ws()
                    map[key] = value()
                    ws()
                    if (atEnd()) fail("unterminated object")
                    when (s[pos]) {
                        ',' -> {
                            pos++
                        }

                        '}' -> {
                            pos++
                            return Obj(map)
                        }

                        else -> {
                            fail("expected ',' or '}'")
                        }
                    }
                }
            } finally {
                depth--
            }
        }

        private fun arr(): Arr {
            if (depth >= maxDepth) fail("maximum nesting depth ($maxDepth) exceeded")
            depth++
            try {
                pos++ // [
                val items = mutableListOf<Json>()
                ws()
                if (!atEnd() && s[pos] == ']') {
                    pos++
                    return Arr(items)
                }
                while (true) {
                    ws()
                    items.add(value())
                    ws()
                    if (atEnd()) fail("unterminated array")
                    when (s[pos]) {
                        ',' -> {
                            pos++
                        }

                        ']' -> {
                            pos++
                            return Arr(items)
                        }

                        else -> {
                            fail("expected ',' or ']'")
                        }
                    }
                }
            } finally {
                depth--
            }
        }

        private fun hexDigit(c: Char): Int =
            when (c) {
                in '0'..'9' -> c - '0'
                in 'a'..'f' -> c - 'a' + 10
                in 'A'..'F' -> c - 'A' + 10
                else -> -1
            }

        private fun string(): String {
            pos++ // opening quote
            val sb = StringBuilder()
            while (true) {
                if (atEnd()) fail("unterminated string")
                val c = s[pos]
                when {
                    c == '"' -> {
                        pos++
                        return sb.toString()
                    }

                    c == '\\' -> {
                        pos++
                        if (atEnd()) fail("unterminated escape")
                        when (val e = s[pos++]) {
                            '"' -> {
                                sb.append('"')
                            }

                            '\\' -> {
                                sb.append('\\')
                            }

                            '/' -> {
                                sb.append('/')
                            }

                            'b' -> {
                                sb.append('\b')
                            }

                            'f' -> {
                                sb.append('\u000C')
                            }

                            'n' -> {
                                sb.append('\n')
                            }

                            'r' -> {
                                sb.append('\r')
                            }

                            't' -> {
                                sb.append('\t')
                            }

                            'u' -> {
                                if (pos + 4 > s.length) fail("bad \\u escape")
                                var code = 0
                                for (i in 0 until 4) {
                                    val d = hexDigit(s[pos + i])
                                    if (d < 0) fail("bad \\u escape")
                                    code = (code shl 4) or d
                                }
                                sb.append(Char(code))
                                pos += 4
                            }

                            else -> {
                                fail("bad escape \\$e")
                            }
                        }
                    }

                    c.code < 0x20 -> {
                        fail("unescaped control character 0x${c.code.toString(16).padStart(2, '0')}")
                    }

                    else -> {
                        pos++
                        sb.append(c)
                    }
                }
            }
        }

        private fun number(): Num {
            val start = pos
            if (!atEnd() && s[pos] == '-') pos++
            if (atEnd()) fail(if (pos == start) "expected a JSON value" else "bad number")
            when (s[pos]) {
                '0' -> {
                    pos++
                }

                in '1'..'9' -> {
                    pos++
                    while (!atEnd() && s[pos] in '0'..'9') pos++
                }

                else -> {
                    fail(if (pos == start) "expected a JSON value" else "bad number")
                }
            }
            if (!atEnd() && s[pos] == '.') {
                pos++
                if (atEnd() || s[pos] !in '0'..'9') fail("bad number")
                while (!atEnd() && s[pos] in '0'..'9') pos++
            }
            if (!atEnd() && (s[pos] == 'e' || s[pos] == 'E')) {
                pos++
                if (!atEnd() && (s[pos] == '+' || s[pos] == '-')) pos++
                if (atEnd() || s[pos] !in '0'..'9') fail("bad number")
                while (!atEnd() && s[pos] in '0'..'9') pos++
            }
            val n = s.substring(start, pos).toDoubleOrNull() ?: fail("bad number")
            if (!n.isFinite()) fail("number out of range")
            return Num(n)
        }
    }
}

/** Small builders so manifest/scene writers stay readable. */
fun jsonObj(vararg pairs: Pair<String, Json?>): Json.Obj {
    val map = LinkedHashMap<String, Json>()
    for ((k, v) in pairs) if (v != null) map[k] = v
    return Json.Obj(map)
}

fun String?.json(): Json? = this?.let { Json.Str(it) }

fun Double.json(): Json = Json.Num(this)

fun Int.json(): Json = Json.Num(toDouble())

fun Long.json(): Json = Json.Num(toDouble())

fun Boolean.json(): Json = Json.Bool(this)

fun List<Double>.jsonVec(): Json = Json.Arr(map { Json.Num(it) })

fun List<String>.jsonArr(): Json = Json.Arr(map { Json.Str(it) })
