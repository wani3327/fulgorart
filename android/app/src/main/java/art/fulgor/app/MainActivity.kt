package art.fulgor.app

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.*
import androidx.activity.ComponentActivity
import androidx.activity.compose.*
import androidx.compose.foundation.*
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.*
import androidx.compose.foundation.pager.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.*
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.*
import androidx.compose.ui.unit.*
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.lifecycleScope
import coil.compose.AsyncImage
import kotlinx.coroutines.*
import org.json.*

class MainActivity : ComponentActivity() {
    private var tab by mutableStateOf("Gallery")
    private var notice by mutableStateOf("")
    private var revision by mutableIntStateOf(0)
    private var inbound by mutableIntStateOf(0)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null) receive(intent)
        if (
            android.os.Build.VERSION.SDK_INT >= 33 &&
                savedInstanceState == null &&
                intent.action == Intent.ACTION_MAIN
        )
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1)
        setContent {
            val dark = isSystemInDarkTheme()
            val scheme =
                if (dark)
                    darkColorScheme(
                        primary = Color(0xffff9676),
                        background = Color(0xff191a18),
                        surface = Color(0xff232421),
                    )
                else
                    lightColorScheme(
                        primary = Color(0xffb63817),
                        background = Color(0xfff8f7f2),
                        surface = Color(0xfffffefa),
                    )
            MaterialTheme(colorScheme = scheme) {
                var viewer by
                    remember(inbound) { mutableStateOf<Pair<List<JSONObject>, Int>?>(null) }
                fun select(name: String) {
                    viewer = null
                    tab = name
                    revision++
                }
                Scaffold(
                    bottomBar = {
                        if (viewer == null)
                            NavigationBar(containerColor = scheme.surface) {
                                for ((name, icon) in
                                    listOf(
                                        "Gallery" to "▦",
                                        "Import" to "＋",
                                        "Tasks" to "☷",
                                        "Settings" to "⚙",
                                    )) {
                                    NavigationBarItem(
                                        tab == name,
                                        { select(name) },
                                        icon = { Text(icon, fontSize = 24.sp) },
                                        label = { Text(name) },
                                    )
                                }
                            }
                    }
                ) { padding ->
                    Column(Modifier.padding(padding).fillMaxSize()) {
                        if (notice.isNotEmpty())
                            Text(
                                notice,
                                Modifier.fillMaxWidth().clickable { notice = "" }.padding(14.dp),
                                color = scheme.primary,
                            )
                        val current = viewer
                        if (current != null) {
                            Viewer(current.first, current.second, tab == "Trash") {
                                viewer = null
                                revision++
                            }
                        } else {
                            Row(
                                Modifier.fillMaxWidth()
                                    .padding(horizontal = 16.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    if (tab == "Gallery") "FulgorArt" else tab,
                                    Modifier.weight(1f),
                                    fontFamily = FontFamily.Serif,
                                    fontSize = 32.sp,
                                    fontWeight = FontWeight.Bold,
                                )
                                if (tab == "Gallery")
                                    TextButton({ select("Trash") }) { Text("Trash") }
                                if (tab == "Trash")
                                    TextButton({ select("Gallery") }) { Text("Back") }
                            }
                            BackHandler(tab != "Gallery") { select("Gallery") }
                            when (tab) {
                                "Gallery",
                                "Trash" ->
                                    Gallery(tab == "Trash", revision, { select("Import") }) {
                                        items,
                                        i ->
                                        viewer = items to i
                                    }
                                "Import" -> ImportForm { select("Tasks") }
                                "Tasks" -> Tasks { id -> viewer = listOf(json("id" to id)) to 0 }
                                "Settings" -> Settings { select(it) }
                            }
                        }
                    }
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        receive(intent)
    }

    @Suppress("DEPRECATION")
    private fun receive(incoming: Intent) {
        if (incoming.action == Intent.ACTION_VIEW) {
            lifecycleScope.launch {
                notice =
                    runCatching {
                            "Signed in as @" +
                                query("callback", "url" to incoming.dataString).getString("user")
                        }
                        .getOrElse { it.message.orEmpty() }
            }
            return
        }
        if (incoming.action !in listOf(Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE)) return
        val uris = linkedSetOf<Uri>()
        if (incoming.action == Intent.ACTION_SEND)
            incoming.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)?.let(uris::add)
        else incoming.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM)?.let(uris::addAll)
        incoming.clipData?.let { clip ->
            repeat(clip.itemCount) { clip.getItemAt(it).uri?.let(uris::add) }
        }
        lifecycleScope.launch {
            notice = "Copying shared media…"
            notice =
                runCatching {
                        require(uris.isNotEmpty()) { "Share an image or video file" }
                        enqueue(
                            json("op" to "local", "args" to json("source_type" to "local")),
                            uris.toList(),
                        )
                        inbound++
                        tab = "Tasks"
                        "Import queued · ${uris.size} files"
                    }
                    .getOrElse { it.message.orEmpty() }
        }
    }
}

@Composable
fun Gallery(trash: Boolean, revision: Int, add: () -> Unit, open: (List<JSONObject>, Int) -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var search by remember { mutableStateOf("") }
    var artist by remember { mutableStateOf("") }
    var oldest by remember { mutableStateOf(false) }
    var post by remember(trash) { mutableStateOf<Long?>(null) }
    var page by remember(search, artist, trash, post, oldest) { mutableIntStateOf(0) }
    var items by remember(trash, post) { mutableStateOf(emptyList<JSONObject>()) }
    var error by remember { mutableStateOf("") }
    var confirmation by remember { mutableStateOf<JSONArray?>(null) }
    var refresh by remember { mutableIntStateOf(0) }
    var filters by remember { mutableStateOf(false) }
    LaunchedEffect(revision, search, artist, oldest, page, post, trash, refresh) {
        delay(180)
        try {
            val filter = json("artist" to artist, "sort" to if (oldest) "oldest" else "newest")
            items =
                ctx.query(
                        "gallery",
                        "query" to search,
                        "filter" to filter,
                        "offset" to 48 * page,
                        "trash" to trash,
                        "post" to post,
                    )
                    .getJSONArray("items")
                    .rows()
            error = ""
        } catch (e: Exception) {
            error = e.message.orEmpty()
            items = emptyList()
        }
    }
    Row(Modifier.padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(
            search,
            { search = it },
            Modifier.weight(1f),
            singleLine = true,
            placeholder = { Text("Search tags, -exclude") },
        )
        TextButton({ filters = !filters }) { Text("Filters") }
    }
    if (filters)
        Row(Modifier.padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(
                artist,
                { artist = it },
                Modifier.weight(1f),
                label = { Text("Artist") },
            )
            TextButton({ oldest = !oldest }) {
                Text(if (oldest) "Oldest first" else "Newest first")
            }
        }
    if (trash)
        Row {
            TextButton({
                scope.launch {
                    runCatching { confirmation = ctx.query("trash_ids").getJSONArray("ids") }
                        .onFailure { error = it.message.orEmpty() }
                }
            }) {
                Text("Empty trash")
            }
            TextButton({
                scope.launch {
                    runCatching {
                            ctx.query("cleanup")
                            refresh++
                        }
                        .onFailure { error = it.message.orEmpty() }
                }
            }) {
                Text("Retry cleanup")
            }
        }
    confirmation?.let { ids ->
        AlertDialog(
            onDismissRequest = { confirmation = null },
            title = { Text("Delete all ${ids.length()} items?") },
            text = {
                Text("This permanently deletes every item in Trash, including hidden results.")
            },
            confirmButton = {
                TextButton({
                    confirmation = null
                    scope.launch {
                        runCatching {
                                ctx.query("empty", "ids" to ids)
                                refresh++
                            }
                            .onFailure { error = it.message.orEmpty() }
                    }
                }) {
                    Text("Delete permanently")
                }
            },
        )
    }
    if (post != null) TextButton({ post = null }) { Text("‹ All posts") }
    if (error.isNotBlank())
        Text(error, Modifier.padding(16.dp), color = MaterialTheme.colorScheme.error)
    if (items.isEmpty() && error.isEmpty())
        Column(
            Modifier.fillMaxSize(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                if (trash) "Trash is empty" else "No artwork here yet",
                style = MaterialTheme.typography.titleLarge,
            )
            if (!trash) Button(add, Modifier.padding(16.dp)) { Text("Import artwork") }
        }
    LazyVerticalGrid(
        GridCells.Adaptive(144.dp),
        contentPadding = PaddingValues(10.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        items(items.size) { i ->
            val row = items[i]
            Box(Modifier.aspectRatio(0.82f).clickable { open(items, i) }) {
                AsyncImage(
                    row.text("thumb"),
                    "Artwork ${row.text("id")}",
                    Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                )
                if (row.optInt("count") > 1)
                    Button({ post = row.getLong("post") }, Modifier.align(Alignment.BottomEnd)) {
                        Text("＋ ${row.text("count")}")
                    }
                if (row.optBoolean("video"))
                    Text("▶", Modifier.background(Color.Black).padding(6.dp), color = Color.White)
            }
        }
        if (page > 0) item { TextButton({ page-- }) { Text("Previous") } }
        if (post == null && items.size == 48) item { TextButton({ page++ }) { Text("Next") } }
    }
}

@Composable
fun Viewer(rows: List<JSONObject>, start: Int, trash: Boolean, close: () -> Unit) {
    val ctx = LocalContext.current
    val pager = rememberPagerState(initialPage = start) { rows.size }
    var zoomed by remember { mutableStateOf(false) }
    BackHandler { close() }
    TextButton(close) { Text("‹ Back") }
    HorizontalPager(pager, userScrollEnabled = !zoomed, modifier = Modifier.fillMaxSize()) { index
        ->
        val row = rows[index]
        val id = row.getLong("id")
        var detail by remember { mutableStateOf<JSONObject?>(null) }
        var revision by remember { mutableIntStateOf(0) }
        var error by remember { mutableStateOf("") }
        val scope = rememberCoroutineScope()
        fun update(op: String, vararg fields: Pair<String, Any?>) {
            scope.launch {
                runCatching {
                        ctx.query(op, "id" to id, *fields)
                        if (op == "trash") close() else revision++
                    }
                    .onFailure { error = it.message.orEmpty() }
            }
        }
        LaunchedEffect(id, revision) {
            runCatching {
                    detail = ctx.query("detail", "id" to id, "trash" to trash)
                    error = ""
                }
                .onFailure { error = it.message.orEmpty() }
        }
        Column(
            Modifier.fillMaxSize()
                .verticalScroll(rememberScrollState(), enabled = !zoomed)
                .padding(horizontal = 14.dp)
        ) {
            if (error.isNotEmpty()) Text(error)
            detail?.let { data ->
                val url = data.getString("original")
                val meta = data.getJSONObject("meta")
                if (row.optBoolean("video") || data.optBoolean("video")) {
                    AndroidView(
                        factory = {
                            VideoView(it).apply video@{
                                setVideoURI(Uri.parse(url))
                                setMediaController(
                                    MediaController(it).apply { setAnchorView(this@video) }
                                )
                            }
                        },
                        modifier = Modifier.fillMaxWidth().height(330.dp),
                        onRelease = { it.stopPlayback() },
                    )
                } else {
                    var zoom by remember { mutableFloatStateOf(1f) }
                    var offset by remember { mutableStateOf(Offset.Zero) }
                    AsyncImage(
                        url,
                        "Original",
                        Modifier.fillMaxWidth()
                            .height(390.dp)
                            .pointerInput(id) {
                                detectTransformGestures { _, pan, factor, _ ->
                                    zoom = (zoom * factor).coerceIn(1f, 6f)
                                    zoomed = zoom > 1
                                    offset = if (zoomed) offset + pan else Offset.Zero
                                }
                            }
                            .graphicsLayer {
                                scaleX = zoom
                                scaleY = zoom
                                translationX = offset.x
                                translationY = offset.y
                            },
                    )
                }
                Text(
                    meta.text("title").ifBlank { "Artwork #$id" },
                    style = MaterialTheme.typography.headlineSmall,
                )
                Text(
                    listOf("artist", "source_type", "status", "caption")
                        .map(meta::text)
                        .filter(String::isNotBlank)
                        .joinToString(" · ")
                )
                if (!trash && meta.text("source_type") == "local") {
                    var title by remember { mutableStateOf(meta.text("title")) }
                    var caption by remember { mutableStateOf(meta.text("caption")) }
                    OutlinedTextField(title, { title = it }, label = { Text("Post title") })
                    OutlinedTextField(caption, { caption = it }, label = { Text("Caption") })
                    TextButton({ update("edit", "title" to title, "caption" to caption) }) {
                        Text("Save post")
                    }
                }
                if (meta.text("status") == "failed" && !trash)
                    TextButton({ update("retry") }) { Text("Return to tagging queue") }
                if (!trash) {
                    var tag by remember { mutableStateOf("") }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        OutlinedTextField(
                            tag,
                            { tag = it },
                            Modifier.weight(1f),
                            label = { Text("Manual tag") },
                        )
                        TextButton({
                            update("add", "name" to tag)
                            tag = ""
                        }) {
                            Text("Add")
                        }
                    }
                }
                for (tag in data.getJSONArray("tags").rows()) Row(
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        tag.text("name") + " · " + tag.text("score").ifBlank { tag.text("source") },
                        Modifier.weight(1f),
                    )
                    if (!trash)
                        TextButton({ update("remove", "tag" to tag.getLong("id")) }) {
                            Text("Remove")
                        }
                }
                OutlinedButton({ update("trash", "trash" to !trash) }) {
                    Text(if (trash) "Restore" else "Move to trash")
                }
            }
        }
    }
}
