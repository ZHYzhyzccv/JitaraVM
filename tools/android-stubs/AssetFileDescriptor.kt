package android.content.res
import java.io.ByteArrayInputStream
import java.io.InputStream
class AssetFileDescriptor : AutoCloseable {
    fun createInputStream(): InputStream = ByteArrayInputStream(ByteArray(0))
    override fun close() {}
}
