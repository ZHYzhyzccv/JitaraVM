package org.json
class JSONObject {
    constructor()
    constructor(source: String)
    fun put(name: String, value: Any?): JSONObject = this
    fun optString(name: String): String = ""
    fun optString(name: String, fallback: String): String = fallback
    fun optLong(name: String, fallback: Long = 0L): Long = fallback
    fun toString(indentSpaces: Int): String = "{}"
}
class JSONArray {
    constructor()
    constructor(source: String)
    fun put(value: Any?): JSONArray = this
    fun length(): Int = 0
    fun optJSONObject(index: Int): JSONObject? = null
}
