package app.linkpoint.worlds.format

/** Pure-Kotlin XML entity escaping and unescaping shared across world-format and world-host. */
object XmlEscape {
    fun escape(text: String): String =
        text
            .replace("&", "&amp;")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
            .replace("\"", "&quot;")

    fun unescape(text: String): String =
        text
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
}
