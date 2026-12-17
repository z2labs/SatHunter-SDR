package io.z2labs.sathunter

import android.content.Context
import android.util.Log
import java.io.File
import java.util.zip.ZipInputStream

/**
 * The ESP-SDR firmware set bundled in the APK (assets/espfw.zip, built by
 * .github/workflows/esp-firmware.yml) is unpacked once per app version into files/espfw/<profile>/,
 * where the engine's installer reads it (manifest.json, flash_args, images).
 */
object EspFirmware {
    fun unpack(context: Context) {
        val dir = File(context.filesDir, "espfw")
        val stamp = File(dir, ".version")
        val version = try {
            context.packageManager.getPackageInfo(context.packageName, 0).let { "${it.versionName}/${it.lastUpdateTime}" }
        } catch (_: Exception) { "?" }
        if (stamp.exists() && stamp.readText() == version) return
        try {
            dir.deleteRecursively()
            dir.mkdirs()
            val root = dir.canonicalPath + File.separator
            context.assets.open("espfw.zip").use { input ->
                ZipInputStream(input).use { zip ->
                    while (true) {
                        val e = zip.nextEntry ?: break
                        val out = File(dir, e.name)
                        if (!out.canonicalPath.startsWith(root)) continue // no paths outside the folder
                        if (e.isDirectory) out.mkdirs() else {
                            out.parentFile?.mkdirs()
                            out.outputStream().use { zip.copyTo(it) }
                        }
                    }
                }
            }
            stamp.writeText(version)
        } catch (e: Exception) {
            Log.w("SatHunter", "no bundled ESP-SDR firmware: $e")
        }
    }
}
