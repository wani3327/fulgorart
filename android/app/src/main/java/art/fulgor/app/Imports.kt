package art.fulgor.app

import android.app.*
import android.content.Context
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.webkit.MimeTypeMap
import androidx.documentfile.provider.DocumentFile
import androidx.work.*
import com.arthenica.ffmpegkit.*
import java.io.File
import java.net.URL
import java.util.UUID
import kotlinx.coroutines.*
import org.json.JSONArray
import org.json.JSONObject

private fun java.io.InputStream.digest(): String {
    val md = java.security.MessageDigest.getInstance("SHA-256")
    val buf = ByteArray(65536)
    while (true) {
        val n = read(buf)
        if (n < 0) break
        md.update(buf, 0, n)
    }
    return android.util.Base64.encodeToString(md.digest(), android.util.Base64.NO_WRAP)
}

private val video =
    setOf("mp4", "m4v", "mov", "webm", "mkv", "avi", "ogv", "mpg", "mpeg", "wmv", "flv")
private val images = setOf("png", "jpg", "jpeg", "gif", "webp")

private fun prepareVideo(file: File) {
    val base =
        arrayOf(
            "-v",
            "error",
            "-threads",
            "1",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "mov,matroska,avi,ogg,mpeg,asf,flv",
        )
    val probe =
        FFprobeKit.executeWithArguments(
            base +
                arrayOf(
                    "-select_streams",
                    "V:0",
                    "-show_entries",
                    "stream=width,height:stream_side_data=rotation:format=format_name:format_tags=major_brand",
                    "-of",
                    "json",
                    "-i",
                    file.path,
                )
        )
    check(ReturnCode.isSuccess(probe.returnCode)) { "Cannot probe ${file.name}" }
    File(file.path + ".ffprobe.tmp").writeText(probe.output)
    val result =
        FFmpegKit.executeWithArguments(
            base +
                arrayOf(
                    "-y",
                    "-xerror",
                    "-t",
                    "3",
                    "-i",
                    file.path,
                    "-map",
                    "0:V:0",
                    "-an",
                    "-sn",
                    "-filter_threads",
                    "1",
                    "-vf",
                    "fps=8:round=up,scale=w='min(320,iw)':h='min(320,ih)':force_original_aspect_ratio=decrease:flags=lanczos,split[a][b];[a]palettegen=max_colors=128[p];[b][p]paletteuse=dither=bayer",
                    "-frames:v",
                    "24",
                    "-loop",
                    "0",
                    "-f",
                    "gif",
                    file.path + ".ffmpeg.tmp",
                )
        )
    check(ReturnCode.isSuccess(result.returnCode)) { "Cannot preview ${file.name}" }
}

fun Context.copyUri(uri: Uri, dest: File) {
    require(uri.scheme == "content") { "Expected an Android content URI" }
    dest.parentFile!!.mkdirs()
    require(!dest.exists()) { "Duplicate filename" }
    contentResolver.openInputStream(uri).use { input ->
        requireNotNull(input) { "Cannot open shared content" }
        dest.outputStream().use { input.copyTo(it) }
    }
}

private fun safe(name: String) =
    name.replace(Regex("[/\\\\\\x00]"), "_").also {
        require(it.isNotBlank() && it != "." && it != "..") { "Invalid filename" }
    }

// Complete copying before the Share activity relinquishes its temporary URI grants.
suspend fun Context.enqueue(
    action: JSONObject,
    uris: List<Uri> = emptyList(),
    tree: Uri? = null,
    dump: Uri? = null,
) =
    withContext(Dispatchers.IO) {
        val dir = File(jobs, UUID.randomUUID().toString()).apply { mkdirs() }
        val media = File(dir, "input")
        val args = action.optJSONObject("args") ?: json()
        val originals = json()
        val files = JSONArray()
        fun stage(uri: Uri, dest: File) {
            copyUri(uri, dest)
            files.put(dest.path)
            if (args.optBoolean("remove_imported"))
                originals.put(
                    dest.path,
                    json("uri" to uri.toString(), "hash" to dest.inputStream().use { it.digest() }),
                )
        }
        fun walk(node: DocumentFile, folder: File) {
            node.listFiles().forEach { child ->
                val dest = File(folder, safe(child.name ?: error("Missing filename")))
                if (child.isDirectory) walk(child, dest)
                else if (dest.extension.lowercase() in images + video + "json")
                    stage(child.uri, dest)
            }
        }
        try {
            if (tree != null)
                walk(requireNotNull(DocumentFile.fromTreeUri(this@enqueue, tree)), media)
            uris.forEachIndexed { index, uri ->
                var name = safe(DocumentFile.fromSingleUri(this@enqueue, uri)?.name ?: "shared")
                if (name.substringAfterLast('.', "").lowercase() !in images + video) {
                    val ext =
                        MimeTypeMap.getSingleton()
                            .getExtensionFromMimeType(contentResolver.getType(uri))
                    if (ext != null) name += ".$ext"
                }
                stage(uri, File(media, "$index/$name"))
            }
            when (action.getString("op")) {
                "local" ->
                    args.put("path", if (files.length() == 1) files.getString(0) else media.path)
                "gallery_dl" -> {
                    args.put("image_dir", media.path)
                    if (dump != null) {
                        val path = File(dir, "dump.json")
                        copyUri(dump, path)
                        args.put("json_file", path.path)
                    }
                    if (args.optBoolean("remove_imported"))
                        Vault.write(File(dir, "sources"), originals)
                }
                "tag" -> if (files.length() > 0) args.put("input", files)
            }
            Vault.write(File(dir, "request"), request(action))
        } catch (e: Exception) {
            dir.deleteRecursively()
            throw e
        }
        schedule(dir)
    }

fun Context.schedule(dir: File) {
    File(dir, "cancel").delete()
    File(dir, "state").writeText("Queued")
    val work =
        OneTimeWorkRequestBuilder<LibraryWork>().setInputData(workDataOf("dir" to dir.name)).build()
    WorkManager.getInstance(this)
        .enqueueUniqueWork("library", ExistingWorkPolicy.APPEND_OR_REPLACE, work)
}

class LibraryWork(val ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    private val dir = File(ctx.jobs, inputData.getString("dir")!!)

    private fun foreground(title: String): ForegroundInfo {
        ctx.getSystemService(NotificationManager::class.java)
            .createNotificationChannel(
                NotificationChannel("library", "Library tasks", NotificationManager.IMPORTANCE_LOW)
            )
        val notice =
            Notification.Builder(ctx, "library")
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle("FulgorArt")
                .setContentText(title)
                .setOngoing(true)
                .addAction(
                    Notification.Action.Builder(
                            null,
                            "Cancel",
                            WorkManager.getInstance(ctx).createCancelPendingIntent(id),
                        )
                        .build()
                )
                .build()
        return if (Build.VERSION.SDK_INT >= 29)
            ForegroundInfo(12, notice, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        else ForegroundInfo(12, notice)
    }

    override suspend fun doWork(): Result =
        withContext(Dispatchers.IO) {
            val status = File(dir, "state")
            val cancel = File(dir, "cancel")
            try {
                if (cancel.exists()) {
                    status.writeText("Cancelled")
                    return@withContext Result.success()
                }
                val req = Vault.read(File(dir, "request"))
                val op = req.getString("op")
                status.writeText("Running · $op")
                setForeground(foreground("Running · $op"))
                if (op == "download") {
                    for (name in listOf("model.onnx", "selected_tags.csv")) {
                        val tmp = File(dir, name)
                        val url =
                            URL(
                                "https://huggingface.co/SmilingWolf/wd-swinv2-tagger-v3/resolve/main/$name?download=true"
                            )
                        val conn =
                            url.openConnection().apply {
                                connectTimeout = 30000
                                readTimeout = 60000
                            }
                        conn.getInputStream().use { src ->
                            tmp.outputStream().use { dst ->
                                val buf = ByteArray(65536)
                                while (true) {
                                    check(!cancel.exists()) { "Cancelled" }
                                    val n = src.read(buf)
                                    if (n < 0) break
                                    dst.write(buf, 0, n)
                                }
                            }
                        }
                        check(
                            tmp.length() > 0 &&
                                (conn.contentLengthLong < 0 ||
                                    tmp.length() == conn.contentLengthLong)
                        )
                    }
                    // Validate the downloaded pair through the actual WD14 input and output paths.
                    val sample = File(dir, "sample.png")
                    sample.outputStream().use {
                        android.graphics.Bitmap.createBitmap(
                                2,
                                2,
                                android.graphics.Bitmap.Config.ARGB_8888,
                            )
                            .compress(android.graphics.Bitmap.CompressFormat.PNG, 100, it)
                    }
                    req.getJSONObject("config")
                        .getJSONObject("tagger")
                        .put("model_path", File(dir, "model.onnx").path)
                        .put("labels_path", File(dir, "selected_tags.csv").path)
                    req.put("op", "tag")
                        .put(
                            "args",
                            json("batch_size" to 1, "input" to JSONArray().put(sample.path)),
                        )
                    ctx.execute(req)
                    sample.delete()
                    for (name in listOf("model.onnx", "selected_tags.csv")) check(
                        File(dir, name).renameTo(File(ctx.models, name))
                    )
                } else {
                    if (op == "local")
                        File(dir, "input")
                            .walk()
                            .filter { it.extension.lowercase() in video }
                            .forEach {
                                check(!cancel.exists()) { "Cancelled" }
                                runCatching { prepareVideo(it) }
                                    .onFailure { e ->
                                        File(dir, "progress")
                                            .appendText("Preview failed: ${e.message}\n")
                                    }
                            }
                    if (op == "tag") {
                        check(
                            File(ctx.models, "model.onnx").exists() &&
                                File(ctx.models, "selected_tags.csv").exists()
                        ) {
                            "Install WD14 in Settings first"
                        }
                        File(dir, "predictions.jsonl").delete()
                    }
                    try {
                        ctx.execute(req, dir)
                    } finally {
                        val map = File(dir, "sources")
                        if (map.exists()) {
                            val sources = Vault.read(map)
                            for (path in sources.keys()) if (!File(path).exists()) {
                                val source = sources.getJSONObject(path)
                                val uri = Uri.parse(source.getString("uri"))
                                val doc = DocumentFile.fromSingleUri(ctx, uri)
                                if (doc != null && doc.exists()) {
                                    val unchanged =
                                        ctx.contentResolver.openInputStream(uri)?.use {
                                            it.digest()
                                        } == source.getString("hash")
                                    if (!unchanged || !doc.delete())
                                        File(dir, "progress")
                                            .appendText("Source retained: changed or unavailable\n")
                                }
                            }
                        }
                    }
                }
                status.writeText("Completed · $op")
                File(dir, "request").delete()
                File(dir, "input").deleteRecursively()
                File(dir, "dump.json").delete()
                File(dir, "sources").delete()
            } catch (e: CancellationException) {
                cancel.createNewFile()
                status.writeText("Cancelled")
                throw e
            } catch (e: Exception) {
                status.writeText(
                    if (cancel.exists()) "Cancelled"
                    else "Failed · " + e.message.orEmpty().take(512)
                )
            }
            Result.success()
        }
}
