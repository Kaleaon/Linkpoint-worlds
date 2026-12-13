package app.linkpoint.worlds.format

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
    data class Obj(val fields: LinkedHashMap<String, Json>) : Json() {
        operator fun get(key: String): Json? = fields[key]
        fun str(key: String): String? = (fields[key] as? Str)?.value
        fun num(key: String): Double? = (fields[key] as? Num)?.value
        fun obj(key: String): Obj? = fields[key] as? Obj
        fun arr(key: String): List<Json> = (fields[key] as? Arr)?.items ?: emptyList()
    }
    data class Arr(val items: List<Json>) : Json()
    data class Str(val value: String) : Json()
    data class Num(val value: Double) : Json()
    data class Bool(val value: Boolean) : Json()
    object Null : Json()

    fun render(indent: Int = 0): String {
        val sb = StringBuilder()
        write(sb, indent)
        return sb.toString()
    }

    private fun write(sb: StringBuilder, indent: Int) {
        when (this) {
            is Obj -> {
                if (fields.isEmpty()) { sb.append("{}"); return }
                sb.append("{\n")
                val pad = "  ".repeat(indent + 1)
                var first = true
                for ((k, v) in fields) {
                    if (!first) sb.append(",\n")
                    first = false
                    sb.append(pad).append(quote(k)).append(": ")
                    v.write(sb, indent + 1)
                }
                sb.append("\n").append("  ".repeat(indent)).append("}")
            }
            is Arr -> {
                if (items.isEmpty()) { sb.append("[]"); return }
                // Short numeric arrays (vectors) stay on one line.
                if (items.all { it is Num } && items.size <= 4) {
                    sb.append(items.joinToString(", ", "[", "]") { numText(it as Num) })
                    return
                }
                sb.append("[\n")
                val pad = "  ".repeat(indent + 1)
                items.forEachIndexed { i, v ->
                    if (i > 0) sb.append(",\n")
                    sb.append(pad); v.write(sb, indent + 1)
                }
                sb.append("\n").append("  ".repeat(indent)).append("]")
            }
            is Str -> sb.append(quote(value))
            is Num -> sb.append(numText(this))
            is Bool -> sb.append(if (value) "true" else "false")
            Null -> sb.append("null")
        }
    }

    companion object {
        fun parse(text: String): Json {
            val p = Parser(text)
            p.ws()
            val v = p.value()
            p.ws()
            require(p.atEnd()) { "trailing characters after JSON value at ${p.pos}" }
            return v
        }

        internal fun numText(n: Num): String {
            val v = n.value
            require(v.isFinite()) { "cannot render non-finite JSON number: $v" }
            return if (v == v.toLong().toDouble() && v in -9.0e15..9.0e15) v.toLong().toString()
            else v.toString()
        }

        internal fun quote(s: String): String {
            val sb = StringBuilder("\"")
            for (c in s) when (c) {
                '"' -> sb.append("\\\"")
                '\\' -> sb.append("\\\\")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                else -> if (c.code < 0x20) sb.append("\\u").append(c.code.toString(16).padStart(4, '0')) else sb.append(c)
            }
            return sb.append('"').toString()
        }
    }

    private class Parser(private val s: String) {
        var pos = 0
        fun atEnd() = pos >= s.length
        fun ws() { while (pos < s.length && s[pos] in " \t\r\n") pos++ }
        private fun fail(msg: String): Nothing = throw IllegalArgumentException("$msg at $pos")

        fun value(): Json {
            if (atEnd()) fail("unexpected end of JSON")
            return when (s[pos]) {
                '{' -> obj()
                '[' -> arr()
                '"' -> Str(string())
                't' -> { expect("true"); Bool(true) }
                'f' -> { expect("false"); Bool(false) }
                'n' -> { expect("null"); Null }
                else -> number()
            }
        }

        private fun expect(lit: String) {
            if (!s.startsWith(lit, pos)) fail("expected $lit")
            pos += lit.length
        }

        private fun obj(): Obj {
            pos++ // {
            val map = LinkedHashMap<String, Json>()
            ws()
            if (!atEnd() && s[pos] == '}') { pos++; return Obj(map) }
            while (true) {
                ws()
                if (atEnd() || s[pos] != '"') fail("expected object key")
                val key = string()
                ws()
                if (atEnd() || s[pos] != ':') fail("expected ':'")
                pos++; ws()
                map[key] = value()
                ws()
                if (atEnd()) fail("unterminated object")
                when (s[pos]) {
                    ',' -> pos++
                    '}' -> { pos++; return Obj(map) }
                    else -> fail("expected ',' or '}'")
                }
            }
        }

        private fun arr(): Arr {
            pos++ // [
            val items = mutableListOf<Json>()
            ws()
            if (!atEnd() && s[pos] == ']') { pos++; return Arr(items) }
            while (true) {
                ws()
                items.add(value())
                ws()
                if (atEnd()) fail("unterminated array")
                when (s[pos]) {
                    ',' -> pos++
                    ']' -> { pos++; return Arr(items) }
                    else -> fail("expected ',' or ']'")
                }
            }
        }

        private fun string(): String {
            pos++ // opening quote
            val sb = StringBuilder()
            while (true) {
                if (atEnd()) fail("unterminated string")
                val c = s[pos++]
                when (c) {
                    '"' -> return sb.toString()
                    '\\' -> {
                        if (atEnd()) fail("unterminated escape")
                        when (val e = s[pos++]) {
                            '"' -> sb.append('"')
                            '\\' -> sb.append('\\')
                            '/' -> sb.append('/')
                            'b' -> sb.append('\b')
                            'f' -> sb.append('')
                            'n' -> sb.append('\n')
                            'r' -> sb.append('\r')
                            't' -> sb.append('\t')
                            'u' -> {
                                if (pos + 4 > s.length) fail("bad \\u escape")
                                sb.append(s.substring(pos, pos + 4).toInt(16).toChar())
                                pos += 4
                            }
                            else -> fail("bad escape \\$e")
                        }
                    }
                    else -> sb.append(c)
                }
            }
        }

        private fun number(): Num {
            val start = pos
            if (!atEnd() && s[pos] == '-') pos++
            while (!atEnd() && s[pos] in "0123456789.eE+-") pos++
            if (start == pos) fail("expected a JSON value")
            val v = s.substring(start, pos).toDoubleOrNull() ?: fail("bad number")
            if (!v.isFinite()) fail("non-finite number")
            return Num(v)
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
fun Boolean.json(): Json = Json.Bool(this)
fun List<Double>.jsonVec(): Json = Json.Arr(map { Json.Num(it) })
fun List<String>.jsonArr(): Json = Json.Arr(map { Json.Str(it) })
