package eu.gryta.insta360stitch

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/** An Insta360 .insp or .insv file. See [Insta360FileBase] for the operations. */
actual class Insta360File private constructor(value: Long) : Insta360FileBase(value) {
    // The same forms are in androidMain/Insta360File.android.kt: change both. Java needs them on this class.
    actual companion object {
        @JvmSynthetic
        actual suspend fun open(path: String, gpu: GpuMode): Insta360File =
            withContext(Dispatchers.IO) { openBlocking(path, gpu) }

        /** See the `suspend` form. */
        @JvmStatic
        @JvmName("open")
        @JvmOverloads
        @Throws(IOException::class)
        fun openBlocking(path: String, gpu: GpuMode = GpuMode.AUTO): Insta360File =
            Insta360File(Native.open(path, gpu == GpuMode.OFF))

        @JvmStatic
        @JvmOverloads
        fun openAsync(
            path: String,
            executor: Executor = defaultExecutor,
            gpu: GpuMode = GpuMode.AUTO,
        ): CompletableFuture<Insta360File> = CompletableFuture.supplyAsync({ openBlocking(path, gpu) }, executor)
    }
}
