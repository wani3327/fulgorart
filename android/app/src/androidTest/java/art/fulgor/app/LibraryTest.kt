package art.fulgor.app

import android.graphics.Bitmap
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class LibraryTest {
    @Test
    fun importTwiceAndReadOriginalThroughJni() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val root = kotlin.io.path.createTempDirectory(context.cacheDir.toPath(), "library").toFile()
        try {
            val file = File(root, "share.png")
            file.outputStream().use {
                Bitmap.createBitmap(12, 12, Bitmap.Config.ARGB_8888)
                    .compress(Bitmap.CompressFormat.PNG, 100, it)
            }
            val config =
                json(
                    "database" to json("path" to File(root, "test.db").path),
                    "storage" to json("backend" to "local", "path" to File(root, "files").path),
                )
            repeat(2) {
                context.execute(
                    json(
                        "config" to config,
                        "op" to "local",
                        "args" to json("source_type" to "local", "path" to file.path),
                    ),
                    root,
                )
            }
            val gallery =
                context.execute(
                    json(
                        "config" to config,
                        "op" to "gallery",
                        "query" to "",
                        "offset" to 0,
                        "filter" to json(),
                        "trash" to false,
                    )
                )
            assertEquals(1, gallery.getJSONArray("items").length())
            val detail =
                context.execute(
                    json("config" to config, "op" to "detail", "id" to 1, "trash" to false)
                )
            assertArrayEquals(file.readBytes(), File(detail.getString("original")).readBytes())
        } finally {
            root.deleteRecursively()
        }
    }
}
