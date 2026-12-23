package eu.gryta.insta360stitch

import com.sun.nio.file.ExtendedOpenOption
import java.io.File
import java.lang.ref.WeakReference
import java.lang.reflect.InvocationTargetException
import java.net.URLClassLoader
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse

class NativeLoaderTest {
    private val bytes = ByteArray(4096) { (it % 251).toByte() }

    @Test
    fun extractsOneTimeAndUsesTheFileAgain() {
        val folder = Files.createTempDirectory("loader-").toFile()
        val first = NativeLoader.extract(bytes, folder, "lib.so")
        assertContentEquals(bytes, first.readBytes())
        assertEquals(first, NativeLoader.extract(bytes, folder, "lib.so"))
        // Only the shared file stays: no temporary files are left.
        assertEquals(listOf(first.name), folder.list()!!.toList())
    }

    @Test
    fun doesNotLoadAFileWithOtherContent() {
        val folder = Files.createTempDirectory("loader-").toFile()
        val shared = NativeLoader.extract(bytes, folder, "lib.so")
        // A file with the same name and length, but other bytes (for example from another user in /tmp).
        shared.writeBytes(ByteArray(bytes.size))
        assertContentEquals(bytes, NativeLoader.extract(bytes, folder, "lib.so").readBytes())
    }

    @Test
    fun doesNotLoadALink() {
        val folder = Files.createTempDirectory("loader-").toFile()
        val shared = NativeLoader.extract(bytes, folder, "lib.so")
        // A link with the name of the shared file to a file with the correct bytes: the other user can change the
        // link after the check.
        val good = Files.createTempFile("loader-good-", ".so")
        Files.write(good, bytes)
        Files.delete(shared.toPath())
        try {
            Files.createSymbolicLink(shared.toPath(), good)
        } catch (e: Exception) {
            return // Windows without the privilege for links
        }
        val loaded = NativeLoader.extract(bytes, folder, "lib.so")
        assertFalse(Files.isSymbolicLink(loaded.toPath()))
        assertContentEquals(bytes, loaded.readBytes())
    }

    @Test
    fun usesAPrivateFileWhenItCannotReadTheSharedFile() {
        val folder = Files.createTempDirectory("loader-").toFile()
        val shared = NativeLoader.extract(bytes, folder, "lib.so")
        // On Windows, the file is locked for a moment when another start moves its file there.
        val lock = try {
            FileChannel.open(
                shared.toPath(), StandardOpenOption.READ, ExtendedOpenOption.NOSHARE_READ, ExtendedOpenOption.NOSHARE_DELETE,
            )
        } catch (e: UnsupportedOperationException) {
            return // not Windows
        }
        lock.use { assertContentEquals(bytes, NativeLoader.extract(bytes, folder, "lib.so").readBytes()) }
    }

    @Test
    fun eachClassLoaderOfAProcessLoadsTheLibrary() {
        // The library as a resource, as in the published jar.
        val jar = Files.createTempDirectory("loader-jar-").toFile()
        val library = File(System.getProperty("insta360stitch.library"))
        library.copyTo(jar.resolve("eu/gryta/insta360stitch/native/${NativeLoader.platform()}/${library.name}"))
        val temp = Files.createTempDirectory("loader-tmp-").toFile()
        // A new process: it does not have the property insta360stitch.library, and Windows can delete the files after it.
        fun start(): Set<String> {
            val process = ProcessBuilder(
                File(System.getProperty("java.home"), "bin/java").path,
                "-Djava.io.tmpdir=$temp",
                "-cp", listOf(jar.path, System.getProperty("java.class.path")).joinToString(File.pathSeparator),
                TwoClassLoaders::class.java.name,
                tempFile("IMG_1.insp", SYNTHETIC_X5), tempFile("x.insp", bytes),
            ).redirectErrorStream(true).start()
            val output = process.inputStream.bufferedReader().readText()
            assertEquals(0, process.waitFor(), output)
            return temp.list()!!.toSet()
        }
        val files = start()
        assertEquals(2, files.size, "$files")
        // The next start uses the same files again.
        assertEquals(files, start())
        temp.deleteRecursively()
        jar.deleteRecursively()
    }
}

/** A process with two class loaders that each have the library, as a server with two web applications. */
internal object TwoClassLoaders {
    @JvmStatic
    fun main(args: Array<String>) {
        val loaders = useTwo(args[0], args[1])
        if (!NativeLoader.platform().startsWith("windows")) return
        // A hot reload: the JVM releases the library of a class loader that is gone, but the worker threads of the
        // stitch still run its code. Windows does not delete the file of a library that is in memory.
        repeat(100) {
            System.gc()
            Thread.sleep(20)
        }
        check(loaders.all { it.get() == null }) { "a class loader is still in memory" }
        for (file in File(System.getProperty("java.io.tmpdir")).listFiles()!!) {
            check(!file.delete()) { "$file is not in memory" }
        }
        // The applications start again and load the same files.
        useTwo(args[0], args[1])
    }

    private fun useTwo(good: String, bad: String): List<WeakReference<ClassLoader>> {
        val urls = System.getProperty("java.class.path").split(File.pathSeparator).map { File(it).toURI().toURL() }
        val loaders = List(2) { URLClassLoader(urls.toTypedArray(), ClassLoader.getPlatformClassLoader()) }
        fun open(loader: ClassLoader, path: String) = try {
            loader.loadClass("eu.gryta.insta360stitch.Insta360File").getMethod("open", String::class.java).invoke(null, path)
        } catch (e: InvocationTargetException) {
            throw e.targetException
        }
        // The two copies are open at the same time and give the same photo.
        val pattern = ByteArray(64 * 32 * 3) { ((it * 7) % 251).toByte() }
        val files = loaders.map { open(it, good) as AutoCloseable }
        val (first, second) = files.map {
            it.javaClass.getMethod("stitchPhoto", ByteArray::class.java, Int::class.java, Int::class.java, Int::class.java)
                .invoke(it, pattern, 64, 32, 3) as ByteArray
        }
        assertContentEquals(first, second)
        files.forEach { it.close() }
        // Each copy throws the exception class of its own class loader, also on a thread of the other application.
        for (context in loaders) for (loader in loaders) {
            Thread.currentThread().contextClassLoader = context
            val e = runCatching { open(loader, bad) }.exceptionOrNull()
            // `check`: the assertions of kotlin.test look for their classes in the context class loader.
            check(loader.loadClass("eu.gryta.insta360stitch.Insta360UnsupportedException").isInstance(e)) {
                "$e of ${e?.javaClass?.classLoader}, not of $loader"
            }
        }
        Thread.currentThread().contextClassLoader = javaClass.classLoader
        return loaders.map { WeakReference(it) }
    }
}
