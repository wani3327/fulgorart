package art.fulgor.app

import android.content.Intent
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.*
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.*
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.*
import androidx.compose.ui.unit.dp
import java.io.File
import kotlinx.coroutines.*
import org.json.*

@Composable
private fun Form(content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
        content = content,
    )
}

@Composable
private fun MutableMap<String, String>.field(key: String, title: String, secret: Boolean = false) {
    OutlinedTextField(
        get(key).orEmpty(),
        { put(key, it) },
        Modifier.fillMaxWidth(),
        label = { Text(title) },
        visualTransformation =
            if (secret) PasswordVisualTransformation() else VisualTransformation.None,
    )
}

@Composable
private fun Choices(names: List<String>, active: String, onSelect: (String) -> Unit) {
    Row(
        Modifier.horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        for (n in names) FilterChip(n == active, { onSelect(n) }, { Text(n) })
    }
}

@Composable
fun ImportForm(done: () -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var mode by remember { mutableStateOf("Files") }
    val values = remember {
        mutableStateMapOf("source_type" to "local", "concurrency" to "1", "max_pages" to "10")
    }
    var remove by remember { mutableStateOf(false) }
    var confirm by remember { mutableStateOf(false) }
    var dump by remember { mutableStateOf<Uri?>(null) }
    var full by remember { mutableStateOf(false) }
    var dry by remember { mutableStateOf(false) }
    var status by remember { mutableStateOf("") }
    fun start(uris: List<Uri> = emptyList(), tree: Uri? = null) {
        status = "Preparing import…"
        scope.launch {
            try {
                val action =
                    when (mode) {
                        "Files" -> {
                            val args = json()
                            for (k in
                                listOf(
                                    "source_type",
                                    "author_name",
                                    "author_id",
                                    "title",
                                    "caption",
                                    "source_post_id",
                                    "source_post_url",
                                )) values[k]?.trim()?.takeIf(String::isNotEmpty)?.let {
                                args.put(k, it)
                            }
                            if (!args.has("source_type")) args.put("source_type", "local")
                            json("op" to "local", "args" to args)
                        }
                        "gallery-dl" ->
                            json(
                                "op" to "gallery_dl",
                                "args" to
                                    json(
                                        "remove_imported" to remove,
                                        "concurrency" to
                                            values.getValue("concurrency").toInt().also {
                                                require(it > 0)
                                            },
                                    ),
                            )
                        else ->
                            json(
                                "op" to "likes",
                                "args" to
                                    json(
                                        "max_pages" to
                                            values.getValue("max_pages").toInt().also {
                                                require(it >= 0)
                                            },
                                        "full" to full,
                                        "dry_run" to dry,
                                    ),
                            )
                    }
                ctx.enqueue(action, uris, tree, dump.takeIf { mode == "gallery-dl" })
                done()
            } catch (e: Exception) {
                status = e.message.orEmpty()
            }
        }
    }
    val files =
        rememberLauncherForActivityResult(OpenMultipleDocuments()) {
            if (it.isNotEmpty()) start(it)
        }
    val dir =
        rememberLauncherForActivityResult(OpenDocumentTree()) { uri ->
            if (uri != null) {
                if (remove && mode == "gallery-dl")
                    try {
                        ctx.contentResolver.takePersistableUriPermission(
                            uri,
                            Intent.FLAG_GRANT_READ_URI_PERMISSION or
                                Intent.FLAG_GRANT_WRITE_URI_PERMISSION,
                        )
                    } catch (e: SecurityException) {
                        status = "Folder does not allow source removal"
                        return@rememberLauncherForActivityResult
                    }
                start(tree = uri)
            }
        }
    val jsonFile = rememberLauncherForActivityResult(OpenDocument()) { dump = it }
    Form {
        Choices(listOf("Files", "gallery-dl", "X likes"), mode) { mode = it }
        if (status.isNotEmpty()) Text(status)
        when (mode) {
            "Files" -> {
                Text("You can also long-press artwork in another app and share it to FulgorArt.")
                Row {
                    Button({ files.launch(arrayOf("image/*", "video/*")) }) { Text("Choose files") }
                    TextButton({ dir.launch(null) }) { Text("Choose folder") }
                }
                Text("Optional post details", style = MaterialTheme.typography.titleMedium)
                values.field("title", "Title")
                values.field("author_name", "Artist")
                values.field("caption", "Caption")
                values.field("source_type", "Source")
                values.field("source_post_id", "Post ID · groups files")
                values.field("source_post_url", "Post URL")
                values.field("author_id", "Artist ID")
            }
            "gallery-dl" -> {
                Text(
                    "Select a folder of downloaded images with JSON sidecars, or select a JSON dump first."
                )
                values.field("concurrency", "Concurrent imports")
                TextButton({ if (dump == null) jsonFile.launch(arrayOf("*/*")) else dump = null }) {
                    Text(if (dump == null) "Choose dump" else "Clear dump")
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(remove, { if (it) confirm = true else remove = false })
                    Text("Remove imported sources")
                }
                if (confirm)
                    AlertDialog(
                        onDismissRequest = { confirm = false },
                        title = { Text("Delete source files?") },
                        text = {
                            Text(
                                "After import, delete successful originals and sidecars, including duplicates, from the selected folder."
                            )
                        },
                        confirmButton = {
                            TextButton({
                                remove = true
                                confirm = false
                            }) {
                                Text("Enable deletion")
                            }
                        },
                    )
                Button({ dir.launch(null) }) { Text("Choose folder") }
            }
            else -> {
                Text(
                    "X API access may incur charges. Sign in using a native X app registered with the callback art.fulgor.app://oauth/callback."
                )
                OutlinedButton({
                    scope.launch {
                        runCatching {
                                ctx.startActivity(
                                    Intent(
                                        Intent.ACTION_VIEW,
                                        Uri.parse(ctx.query("login").getString("url")),
                                    )
                                )
                            }
                            .onFailure { status = it.message.orEmpty() }
                    }
                }) {
                    Text("Sign in with X")
                }
                values.field("max_pages", "Maximum pages · 0 for all")
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(full, { full = it })
                    Text("Continue past known posts")
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(dry, { dry = it })
                    Text("Dry run")
                }
                Button({ start() }) { Text("Read likes") }
            }
        }
    }
}

@Composable
fun Tasks(open: (Long) -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val fields = remember { mutableStateMapOf("size" to "4") }
    var error by remember { mutableStateOf("") }
    var logs by remember { mutableStateOf(emptyList<JobRow>()) }
    var stats by remember { mutableStateOf("") }
    var export by remember { mutableStateOf<File?>(null) }
    val save =
        rememberLauncherForActivityResult(CreateDocument("application/x-ndjson")) { uri ->
            if (uri != null)
                scope.launch(Dispatchers.IO) {
                    runCatching {
                            ctx.contentResolver.openOutputStream(uri)!!.use { out ->
                                export!!.inputStream().use { it.copyTo(out) }
                            }
                        }
                        .onFailure { error = it.message.orEmpty() }
                }
        }
    fun tag(uris: List<Uri> = emptyList(), inputs: List<String> = emptyList()) {
        scope.launch {
            runCatching {
                    val size = fields.getValue("size").toInt()
                    require(size in 1..100)
                    val args =
                        json(
                            "input" to JSONArray(inputs),
                            "batch_size" to size,
                            "max_batches" to fields["batches"]?.takeIf { it.isNotBlank() }?.toInt(),
                        )
                    ctx.enqueue(json("op" to "tag", "args" to args), uris)
                }
                .onFailure { error = it.message.orEmpty() }
        }
    }
    val predict =
        rememberLauncherForActivityResult(OpenMultipleDocuments()) { if (it.isNotEmpty()) tag(it) }
    LaunchedEffect(Unit) {
        while (true) {
            logs =
                withContext(Dispatchers.IO) {
                    ctx.jobs
                        .listFiles()
                        .orEmpty()
                        .sortedByDescending { it.lastModified() }
                        .take(32)
                        .mapNotNull { dir ->
                            runCatching {
                                    JobRow(
                                        dir,
                                        File(dir, "state").readText(),
                                        File(dir, "progress")
                                            .takeIf { it.exists() }
                                            ?.useLines { it.lastOrNull() }
                                            .orEmpty(),
                                        File(dir, "ids")
                                            .takeIf { it.exists() }
                                            ?.useLines { it.lastOrNull()?.toLongOrNull() },
                                    )
                                }
                                .getOrNull()
                        }
                }
            stats =
                runCatching {
                        ctx.query("stats").getJSONArray("sources").rows().joinToString("\n") {
                            "${it.text("source")} · ${it.text("images")} items · ${it.text("queued")} queued · ${it.text("failed")} failed"
                        }
                    }
                    .getOrDefault("")
            delay(1800)
        }
    }
    Form {
        if (error.isNotEmpty()) Text(error, color = MaterialTheme.colorScheme.error)
        if (stats.isNotBlank()) Text(stats)
        for (row in logs.take(8)) {
            val dir = row.dir
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp)) {
                    Text(row.state, style = MaterialTheme.typography.titleMedium)
                    if (row.progress.isNotEmpty())
                        Text(row.progress.takeLast(260), style = MaterialTheme.typography.bodySmall)
                    Row {
                        if (row.state.startsWith("Running") || row.state == "Queued")
                            TextButton({ File(dir, "cancel").createNewFile() }) { Text("Cancel") }
                        else if (File(dir, "request").exists())
                            TextButton({ ctx.schedule(dir) }) { Text("Retry") }
                        row.id?.let { id -> TextButton({ open(id) }) { Text("View artwork") } }
                        val lines = File(dir, "predictions.jsonl")
                        if (lines.exists())
                            TextButton({
                                export = lines
                                save.launch("predictions.jsonl")
                            }) {
                                Text("Export JSONL")
                            }
                    }
                    val result = File(dir, "predictions.jsonl")
                    if (result.exists())
                        Text(
                            result.bufferedReader().use { it.readLine().orEmpty() }.take(420),
                            style = MaterialTheme.typography.bodySmall,
                        )
                }
            }
        }
        Text("WD14 tagging", style = MaterialTheme.typography.titleLarge)
        fields.field("size", "Images per batch")
        fields.field("batches", "Maximum batches · blank for all")
        Button({ tag() }) { Text("Run tagging queue") }
        Text("Predict without adding to your gallery")
        OutlinedButton({ predict.launch(arrayOf("image/*")) }) { Text("Choose images") }
        fields.field("urls", "URLs or r2:// keys, one per line")
        TextButton(
            { tag(inputs = fields["urls"].orEmpty().lines().filter(String::isNotBlank)) },
            enabled = !fields["urls"].isNullOrBlank(),
        ) {
            Text("Predict links")
        }
    }
}

private data class JobRow(val dir: File, val state: String, val progress: String, val id: Long?)

@Composable
fun Settings(select: (String) -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val fields = remember {
        mutableStateMapOf<String, String>().apply {
            val settings = ctx.settings()
            for (k in settings.keys()) put(k, settings.text(k))
        }
    }
    var status by remember { mutableStateOf("") }
    var target by remember { mutableStateOf("") }
    val file =
        rememberLauncherForActivityResult(OpenDocument()) { uri ->
            if (uri != null)
                scope.launch {
                    status =
                        runCatching {
                                withContext(Dispatchers.IO) {
                                    val tmp = File(ctx.models, "$target.part")
                                    tmp.delete()
                                    ctx.copyUri(uri, tmp)
                                    check(tmp.renameTo(File(ctx.models, target)))
                                    "Installed $target"
                                }
                            }
                            .getOrElse { it.message.orEmpty() }
                }
        }
    Form {
        Text("Library storage", style = MaterialTheme.typography.titleMedium)
        val mode = fields["mode"] ?: "local"
        Choices(listOf("local", "r2", "remote"), mode) { fields["mode"] = it }
        Text(
            when (mode) {
                "local" -> "Private storage on this device. Uninstalling removes this library."
                "r2" -> "Separate on-device database with media in your R2 bucket."
                else ->
                    "Worker mode uses the server for import and tagging. Gallery browsing requires a device database."
            }
        )
        if (mode == "remote") {
            fields.field("server", "HTTPS worker origin")
            fields.field("token", "Worker token", true)
        }
        Text("R2 · also used for direct r2:// predictions")
        fields.field("endpoint", "R2 endpoint")
        fields.field("bucket", "Bucket")
        fields.field("access", "Access key ID", true)
        fields.field("secret", "Secret key", true)
        fields.field("client", "X client ID")
        fields.field("general", "General threshold · 0.35")
        fields.field("character", "Character threshold · 0.75")
        if (status.isNotBlank()) Text(status)
        Button({
            runCatching {
                    if (mode == "r2")
                        require(
                            fields["endpoint"].orEmpty().startsWith("https://") &&
                                listOf("bucket", "access", "secret").all {
                                    !fields[it].isNullOrBlank()
                                }
                        ) {
                            "Complete the R2 settings"
                        }
                    if (mode == "remote")
                        require(
                            fields["server"].orEmpty().startsWith("https://") &&
                                !fields["token"].isNullOrBlank()
                        ) {
                            "Set HTTPS origin and worker token"
                        }
                    for (k in listOf("general", "character")) fields[k]
                        ?.takeIf { it.isNotBlank() }
                        ?.let { require(it.toDouble() in 0.0..1.0) }
                    Vault.write(ctx.settingsFile, JSONObject(fields.toMap()))
                    select(if (mode == "remote") "Tasks" else "Gallery")
                }
                .onFailure { status = it.message.orEmpty() }
        }) {
            Text("Save settings")
        }
        Text("On-device model", style = MaterialTheme.typography.titleMedium)
        Text(
            "Install matching WD14 model and labels. The default SwinV2 download is large. Use Wi-Fi."
        )
        OutlinedButton({
            scope.launch {
                ctx.enqueue(json("op" to "download"))
                select("Tasks")
            }
        }) {
            Text("Download WD14 SwinV2")
        }
        for (name in listOf("model.onnx", "selected_tags.csv")) TextButton({
            target = name
            file.launch(arrayOf("*/*"))
        }) {
            Text(if (File(ctx.models, name).exists()) "Replace $name" else "Choose $name")
        }
    }
}
