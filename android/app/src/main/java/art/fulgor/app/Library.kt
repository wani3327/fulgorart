package art.fulgor.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

object Native {
    init {
        // The AWS SDK reads PEM directories via rustls-native-certs.
        val roots = File("/apex/com.android.conscrypt/cacerts")
        android.system.Os.setenv(
            "SSL_CERT_DIR",
            if (roots.isDirectory) roots.path else "/system/etc/security/cacerts",
            false,
        )
        System.loadLibrary("fulgorart_android")
    }

    external fun init(context: Context)

    external fun call(input: String, job: String): String
}

fun json(vararg fields: Pair<String, Any?>) =
    JSONObject().also { obj -> for ((key, value) in fields) obj.put(key, value) }

fun JSONArray.rows() = List(length()) { getJSONObject(it) }

fun JSONObject.text(key: String) = if (isNull(key)) "" else getString(key)

// Keep credentials and durable job descriptions in private, authenticated files.
object Vault {
    private val key: SecretKey by lazy {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        store.getKey("fulgor", null) as? SecretKey
            ?: KeyGenerator.getInstance("AES", "AndroidKeyStore").run {
                init(
                    KeyGenParameterSpec.Builder(
                            "fulgor",
                            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                        )
                        .setBlockModes("GCM")
                        .setEncryptionPaddings("NoPadding")
                        .build()
                )
                generateKey()
            }
    }

    fun write(file: File, value: JSONObject) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val tmp = File(file.parentFile, file.name + ".part")
        tmp.writeBytes(cipher.iv + cipher.doFinal(value.toString().toByteArray()))
        check(tmp.renameTo(file)) { "Cannot save settings" }
    }

    fun read(file: File): JSONObject {
        val bytes = file.readBytes()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, bytes, 0, 12))
        return JSONObject(String(cipher.doFinal(bytes, 12, bytes.size - 12)))
    }
}

val Context.settingsFile
    get() = File(filesDir, "settings")
val Context.jobs
    get() = File(filesDir, "jobs").apply { mkdirs() }
val Context.models
    get() = File(filesDir, "models").apply { mkdirs() }

fun Context.settings() =
    if (settingsFile.exists()) Vault.read(settingsFile) else json("mode" to "local")

fun Context.request(action: JSONObject, settings: JSONObject = settings()): JSONObject {
    val mode = settings.optString("mode", "local")
    val dir = File(filesDir, mode)
    val config =
        json(
            "database" to
                json(
                    "path" to File(dir, "fulgorart.db").path,
                    "backend" to if (mode == "remote") "remote" else "sqlite",
                    "endpoint" to settings.text("server"),
                ),
            "storage" to
                json(
                    "backend" to mode,
                    "path" to File(dir, "media").path,
                    "bucket" to settings.text("bucket"),
                    "endpoint" to settings.text("endpoint"),
                ),
            "ingest" to json("decode_memory_mib" to 128),
            "tagger" to
                json(
                    "model_path" to File(models, "model.onnx").path,
                    "labels_path" to File(models, "selected_tags.csv").path,
                    "general_threshold" to settings.text("general").toDoubleOrNull(),
                    "character_threshold" to settings.text("character").toDoubleOrNull(),
                ),
        )
    action.put("config", config)
    for (key in listOf("access", "secret", "client", "token")) action.put(key, settings.text(key))
    return action
}

private val tokenLock = Any()

fun Context.execute(req: JSONObject, job: File? = null): JSONObject {
    Native.init(applicationContext)
    val reply =
        if (req.text("op") in listOf("likes", "callback"))
            synchronized(tokenLock) {
                val db =
                    File(req.getJSONObject("config").getJSONObject("database").getString("path"))
                val file = File(db.parentFile, "x-token.json")
                val vault = File(db.parentFile, "x-token.enc")
                if (!file.exists() && vault.exists()) file.writeText(Vault.read(vault).toString())
                try {
                    JSONObject(Native.call(req.toString(), job?.path.orEmpty()))
                } finally {
                    if (file.exists()) {
                        Vault.write(vault, JSONObject(file.readText()))
                        file.delete()
                    }
                }
            }
        else JSONObject(Native.call(req.toString(), job?.path.orEmpty()))
    check(!reply.has("error")) { reply.text("error") }
    return reply
}

suspend fun Context.query(op: String, vararg fields: Pair<String, Any?>) =
    withContext(Dispatchers.IO) { execute(request(json("op" to op, *fields))) }
