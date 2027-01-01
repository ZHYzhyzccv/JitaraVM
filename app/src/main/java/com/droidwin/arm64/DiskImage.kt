package com.droidwin.arm64

import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID

/**
 * A virtual disk entry. Legacy Stage1D records decode as EXTERNAL, so existing
 * SAF entries remain usable after the DiskDepot migration.
 */
data class DiskImage(
    val id: String = UUID.randomUUID().toString(),
    val uri: String,
    val fileName: String,
    val alias: String,
    val sizeBytes: Long,
    val format: String,
    val storageMode: String = STORAGE_EXTERNAL,
    val managedPath: String? = null,
    val sha256: String? = null,
    val validation: String = VALIDATION_UNCHECKED,
    val inspectionNote: String? = null
) {
    val isManaged: Boolean get() = storageMode == STORAGE_MANAGED && !managedPath.isNullOrBlank()
    val isHeaderCheckSupported: Boolean get() = format.uppercase() in NATIVE_FORMATS

    companion object {
        const val STORAGE_EXTERNAL = "external"
        const val STORAGE_MANAGED = "disk_depot"
        const val VALIDATION_VERIFIED = "verified"
        const val VALIDATION_CATALOGUED = "catalogued"
        const val VALIDATION_UNCHECKED = "unchecked"
        const val VALIDATION_HEADER_VERIFIED = "header_verified"
        const val VALIDATION_EXTENSION_ONLY = "extension_only"
        const val VALIDATION_HEADER_MISMATCH = "header_mismatch"

        // The Stage1D native image checker currently validates only IMG/RAW-like
        // files and QCOW2. Other known formats can be catalogued, but are not
        // advertised as bootable until their parser/backend is implemented.
        val NATIVE_FORMATS = setOf("IMG", "RAW", "BIN", "QCOW2")

        fun encode(images: List<DiskImage>): String {
            val array = JSONArray()
            images.forEach { image ->
                array.put(JSONObject().apply {
                    put("id", image.id)
                    put("uri", image.uri)
                    put("fileName", image.fileName)
                    put("alias", image.alias)
                    put("sizeBytes", image.sizeBytes)
                    put("format", image.format)
                    put("storageMode", image.storageMode)
                    put("managedPath", image.managedPath)
                    put("sha256", image.sha256)
                    put("validation", image.validation)
                    put("inspectionNote", image.inspectionNote)
                })
            }
            return array.toString()
        }

        fun decode(encoded: String): List<DiskImage> {
            return try {
                val array = JSONArray(encoded)
                buildList {
                    for (index in 0 until array.length()) {
                        val item = array.optJSONObject(index) ?: continue
                        val uri = item.optString("uri", "")
                        val managedPath = item.optString("managedPath", "").takeIf { it.isNotBlank() }
                        if (uri.isBlank() && managedPath == null) continue
                        val fileName = item.optString("fileName", "disk.img")
                        add(
                            DiskImage(
                                id = item.optString("id").ifBlank { UUID.randomUUID().toString() },
                                uri = uri,
                                fileName = fileName,
                                alias = item.optString("alias", fileName),
                                sizeBytes = item.optLong("sizeBytes", 0L),
                                format = item.optString("format", fileName.substringAfterLast('.', "IMG").uppercase()),
                                storageMode = item.optString("storageMode", STORAGE_EXTERNAL),
                                managedPath = managedPath,
                                sha256 = item.optString("sha256", "").takeIf { it.isNotBlank() },
                                validation = item.optString("validation", VALIDATION_UNCHECKED),
                                inspectionNote = item.optString("inspectionNote", "").takeIf { it.isNotBlank() }
                            )
                        )
                    }
                }
            } catch (_: Exception) {
                emptyList()
            }
        }
    }
}
