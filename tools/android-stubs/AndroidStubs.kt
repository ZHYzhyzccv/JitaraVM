package android.content

import android.net.Uri
import android.os.CancellationSignal
import android.content.res.AssetFileDescriptor
import java.io.OutputStream

open class Context {
    open val filesDir: java.io.File get() = java.io.File("/tmp/jitara-stub")
    open val contentResolver: ContentResolver get() = ContentResolver()
}

open class ContentResolver {
    open fun openAssetFileDescriptor(uri: Uri, mode: String, signal: CancellationSignal?): AssetFileDescriptor? = null
    open fun openOutputStream(uri: Uri, mode: String): OutputStream? = null
}
