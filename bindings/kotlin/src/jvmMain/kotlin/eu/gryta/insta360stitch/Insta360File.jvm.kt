package eu.gryta.insta360stitch

import java.util.concurrent.CompletableFuture
import java.util.concurrent.Executor

/** An Insta360 .insp or .insv file. See [Insta360FileBase] for the operations. */
actual class Insta360File private constructor(value: Long) : Insta360FileBase(value) {
    // The same forms are in androidMain/Insta360File.android.kt: change both. Java needs them on this class.
    actual companion object {
        @JvmSynthetic
        actual suspend fun open(path: String, gpu: GpuMode, diveCase: DiveCase?): Insta360File =
            createOnIo { openBlocking(path, gpu, diveCase) }

        /** See the `suspend` form. */
        @JvmStatic
        @JvmName("open")
        @JvmOverloads
        @Throws(IOException::class)
        fun openBlocking(path: String, gpu: GpuMode = GpuMode.AUTO, diveCase: DiveCase? = null): Insta360File =
            Insta360File(Native.open(path, gpu == GpuMode.OFF, diveCase?.option))

        @JvmStatic
        @JvmOverloads
        fun openAsync(
            path: String,
            executor: Executor = defaultExecutor,
            gpu: GpuMode = GpuMode.AUTO,
            diveCase: DiveCase? = null,
        ): CompletableFuture<Insta360File> = CompletableFuture.supplyAsync({ openBlocking(path, gpu, diveCase) }, executor)
    }
}
