package android.os
class CancellationSignal { fun throwIfCanceled() {} }
class StatFs(path: String) { val availableBytes: Long get() = Long.MAX_VALUE }
