package android.os
import java.io.Closeable
import java.io.File
class ParcelFileDescriptor private constructor(val fd: Int) : Closeable {
    override fun close() {}
    companion object {
        const val MODE_READ_ONLY = 0x10000000
        fun open(file: File, mode: Int): ParcelFileDescriptor = ParcelFileDescriptor(7)
    }
}
