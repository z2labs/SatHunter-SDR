package io.z2labs.sathunter

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

/**
 * Field test of a live pass, no laptop needed: the engine logs the receiver, the satellite and
 * every decoded frame once a second and records the channel IQ; this class adds a screenshot
 * every 30 s and at the end zips the folder into Downloads/SatHunter and offers to share it
 * (for example into a Claude chat, for the analysis).
 */
class FieldTest(
    private val ctx: Context,
    private val engine: Engine,
    /** Screenshot of the app window into the file, then call the callback */
    private val grab: (File, () -> Unit) -> Unit,
) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var shots: Job? = null
    private val _saved = MutableStateFlow<String?>(null)
    /** Note for the screen when a field test was saved (or failed) */
    val saved: StateFlow<String?> = _saved

    /** The zip to share, once saved */
    private val _share = MutableStateFlow<Uri?>(null)
    val share: StateFlow<Uri?> = _share

    fun clearSaved() {
        _saved.value = null
    }

    fun clearShare() {
        _share.value = null
    }

    fun toggle(running: Boolean) {
        scope.launch { if (running) stop() else start() }
    }

    private fun start() {
        val base = File(ctx.filesDir, "fieldtests").apply { mkdirs() }
        val r = engine.cmd("field_start", JSONObject().put("dir", base.absolutePath))
        if (!r.optBoolean("ok")) {
            _saved.value = "Field test: ${r.optString("error", "could not start")}"
            return
        }
        engine.refreshNow()
        shots = scope.launch {
            delay(5_000)
            while (isActive) {
                val p = engine.cmd("field_screen").optString("path")
                if (p.isEmpty() || p == "null") break
                grab(File(p)) {}
                delay(30_000)
            }
        }
    }

    private fun stop() {
        shots?.cancel()
        shots = null
        val r = engine.cmd("field_stop")
        engine.refreshNow()
        val dir = File(r.optString("dir").ifEmpty { return })
        val sum = r.optJSONObject("summary")
        val name = dir.name + ".zip"
        try {
            val uri = zipToDownloads(dir, name)
            dir.deleteRecursively()
            val frames = sum?.optLong("frames") ?: 0
            val secs = (sum?.optDouble("duration_s") ?: 0.0).toInt()
            _saved.value = "Field test saved: Downloads/SatHunter/$name (%d:%02d, $frames frames)".format(secs / 60, secs % 60)
            _share.value = uri
        } catch (e: Exception) {
            _saved.value = "Field test kept in the app folder, zip failed: ${e.message}"
        }
    }

    /** Zip the folder into Downloads/SatHunter (Android 10+) or the app's own files folder */
    private fun zipToDownloads(dir: File, name: String): Uri? {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, name)
                put(MediaStore.Downloads.MIME_TYPE, "application/zip")
                put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/SatHunter")
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val res = ctx.contentResolver
            val u = res.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IllegalStateException("no Downloads entry")
            res.openOutputStream(u)?.use { zip(dir, it) } ?: throw IllegalStateException("cannot write Downloads")
            res.update(u, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
            return u
        }
        val out = File(ctx.getExternalFilesDir("fieldtests") ?: ctx.filesDir, name)
        out.outputStream().use { zip(dir, it) }
        return null
    }

    private fun zip(dir: File, os: java.io.OutputStream) {
        ZipOutputStream(os.buffered()).use { z ->
            dir.listFiles()?.sortedBy { it.name }?.forEach { f ->
                if (!f.isFile || f.name.endsWith(".tmp")) return@forEach
                z.putNextEntry(ZipEntry(dir.name + "/" + f.name))
                f.inputStream().use { it.copyTo(z) }
                z.closeEntry()
            }
        }
    }

    /** Share sheet for the saved zip */
    fun shareIntent(u: Uri): Intent =
        Intent.createChooser(
            Intent(Intent.ACTION_SEND).apply {
                type = "application/zip"
                putExtra(Intent.EXTRA_STREAM, u)
                putExtra(Intent.EXTRA_TEXT, "SatHunterSDR field test: please analyse this pass (log.jsonl, channel IQ, screenshots).")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            },
            "Share the field test",
        )
}
