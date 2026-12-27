package io.z2labs.sathunter

import android.content.res.Configuration
import androidx.compose.ui.platform.LocalConfiguration

import android.Manifest
import android.content.pm.PackageManager
import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Radio
import androidx.compose.material.icons.filled.SatelliteAlt
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import io.z2labs.sathunter.ui.Bg
import io.z2labs.sathunter.ui.Panel
import io.z2labs.sathunter.ui.ReceiverScreen
import io.z2labs.sathunter.ui.SatHunterTheme
import io.z2labs.sathunter.ui.SatScreen
import io.z2labs.sathunter.ui.ScreenGuard
import io.z2labs.sathunter.ui.SettingsScreen
import io.z2labs.sathunter.ui.UpdateBanner

class MainActivity : ComponentActivity() {
    private lateinit var engine: Engine
    private val audio = AudioOut()
    private lateinit var compass: Compass
    private lateinit var gps: Gps
    private lateinit var usb: UsbSdrs
    private lateinit var recorder: IqRecorder
    private lateinit var field: FieldTest
    private lateinit var updater: Updater
    private val prefs by lazy { getSharedPreferences("ui", MODE_PRIVATE) }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Edge to edge on every Android version (Android 15+ enforces it): transparent system bars,
        // the Scaffold pads its content and the navigation bar by the system bar insets
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        engine = Engine(filesDir.absolutePath)
        Thread { EspFirmware.unpack(applicationContext) }.start()
        compass = Compass(this)
        gps = Gps(this) { l ->
            engine.gps(l.latitude, l.longitude, if (l.hasAltitude()) l.altitude else 0.0)
            compass.setPosition(l.latitude, l.longitude, l.altitude)
        }
        recorder = IqRecorder(this, engine)
        field = FieldTest(this, engine) { f, done -> runOnUiThread { grabScreen(f, done) } }
        updater = Updater(applicationContext).also { Updater.instance = it }
        usb = UsbSdrs(this, engine)
        usb.register()
        setContent { SatHunterTheme { App() } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        usb.handleIntent(intent)
    }

    /** Full screen: system bars away (a swipe from the edge shows them for a moment). */
    private fun immersive(on: Boolean) {
        val c = WindowCompat.getInsetsController(window, window.decorView)
        if (on) {
            c.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            c.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            c.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    override fun onResume() {
        super.onResume()
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        engine.startPolling()
        if (prefs.getBoolean("compass", true)) compass.start()
        if (engine.status.value.followGps && hasLocation()) gps.start()
    }

    override fun onPause() {
        // Something else in front (an install / Play Protect dialog, another app): let the screen
        // time out as usual; our screen saver cannot draw over it (2026-11-05: a pending install
        // dialog kept the AMOLED lit all night)
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        engine.stopPolling()
        compass.stop()
        gps.stop()
        super.onPause()
    }

    override fun onDestroy() {
        usb.unregister()
        audio.stop()
        super.onDestroy()
    }

    private fun hasLocation() =
        ContextCompat.checkSelfPermission(this, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED ||
            ContextCompat.checkSelfPermission(this, Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED

    @Composable
    private fun App() {
        val st by engine.status.collectAsState()
        val list by engine.satList.collectAsState()
        val detail by engine.detail.collectAsState()
        val sstvPic by engine.sstvPic.collectAsState()
        val geoscanPic by engine.geoscanPic.collectAsState()
        val error by engine.error.collectAsState()
        val pose by compass.pose.collectAsState()
        val gpsInfo by gps.info.collectAsState()
        var tab by remember { mutableIntStateOf(0) }
        var muted by remember { mutableStateOf(false) }
        var volume by remember { mutableFloatStateOf(prefs.getFloat("volume", 1f)) }
        var compassOn by remember { mutableStateOf(prefs.getBoolean("compass", true)) }
        var radarOn by remember { mutableStateOf(prefs.getBoolean("radar", true)) }
        var fullscreen by remember { mutableStateOf(prefs.getBoolean("fullscreen", false)) }
        var guardMin by remember { mutableIntStateOf(prefs.getInt("guard_min", 2)) }
        val askLocation = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { r ->
            if (r.values.any { it }) gps.start()
        }

        // A permitted USB SDR switches over by itself. Without one the app stays stopped and quiet;
        // the demo source runs only when picked in Settings
        LaunchedEffect(Unit) {
            usb.scan()
            usb.handleIntent(intent)
            if (st.followGps && !hasLocation()) {
                askLocation.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
            }
        }
        LaunchedEffect(st.running) { if (st.running) audio.start() else audio.stop() }
        // Look for a newer release once per start; the lab link can ask for an update too
        val upd by updater.state.collectAsState()
        var updDismissed by remember { mutableStateOf(false) }
        // The Play build never updates itself (Play policy): Play does it
        LaunchedEffect(Unit) { if (BuildConfig.SELF_UPDATE) updater.check() }
        // The lab link's /screenshot: grab this window (PixelCopy sees what is on screen,
        // the spectrum's surfaces included) and hand the JPEG to the engine
        var shot by remember { mutableStateOf(false) }
        LaunchedEffect(st.screenshotReq) {
            val n = st.screenshotReq
            if (n > 0) {
                // without the screen saver's summary: the picture is for the spectrum
                shot = true
                kotlinx.coroutines.delay(400)
                grabScreen(java.io.File(filesDir, "lab_screen.jpg")) { engine.screenshotDone(n) }
                kotlinx.coroutines.delay(600)
                shot = false
            }
        }
        // Battery level and voltage into the status and the field test log
        LaunchedEffect(Unit) {
            engine.app(BuildConfig.VERSION_NAME, BuildConfig.GIT_REV)
            while (true) {
                io.z2labs.sathunter.ui.readBattery(this@MainActivity)?.let { engine.battery(it) }
                kotlinx.coroutines.delay(10_000)
            }
        }
        // Wi-Fi and storage into the system statistics
        LaunchedEffect(Unit) {
            val net = NetStats(applicationContext)
            while (true) {
                val n = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) { runCatching { Pair(net.read(), filesDir.usableSpace / 1048576.0) }.getOrNull() }
                n?.let { engine.device(it.first, it.second) }
                kotlinx.coroutines.delay(10_000)
            }
        }
        LaunchedEffect(st.updateReq) {
            if (BuildConfig.SELF_UPDATE && st.updateReq > 0) { updDismissed = false; updater.check(st.updatePrerelease, thenInstall = true) }
        }
        // An ESP32 without ESP-SDR, or with older firmware than the app carries: offer it once per board
        var espAsked by remember { mutableStateOf("") }
        val espKey = "${st.esp.offer}/${st.esp.chip}/${st.esp.firmware}"
        if (st.esp.offer.isNotEmpty() && !st.esp.flashing && espAsked != espKey) {
            androidx.compose.material3.AlertDialog(
                onDismissRequest = { espAsked = espKey },
                title = { androidx.compose.material3.Text(if (st.esp.offer == "install") "ESP32 without ESP-SDR" else "ESP-SDR firmware update") },
                text = {
                    androidx.compose.material3.Text(
                        if (st.esp.offer == "install") "An ESP32 is plugged in, but no ESP-SDR firmware answers on it. Install ESP-SDR (github.com/ESPARGOS/esp-sdr) over this cable? The app finds out which chip it is and writes the matching firmware; whatever is on the board now is overwritten."
                        else "The ESP32-${st.esp.chip} runs ${st.esp.firmware.ifEmpty { "an older firmware" }}; the app carries ESP-SDR ${st.esp.bundledDate} ${st.esp.bundledRevision}. Install it? About a minute, the board restarts twice.",
                    )
                },
                confirmButton = { androidx.compose.material3.TextButton(onClick = { espAsked = espKey; engine.espFlash() }) { androidx.compose.material3.Text("Install") } },
                dismissButton = { androidx.compose.material3.TextButton(onClick = { espAsked = espKey }) { androidx.compose.material3.Text("Not now") } },
            )
        }
        // The engine closes a recording itself when the receiver stops: publish the file
        LaunchedEffect(st.recording == null) { if (st.recording == null) recorder.finishedElsewhere() }
        val saved by recorder.saved.collectAsState()
        LaunchedEffect(saved) {
            saved?.let {
                android.widget.Toast.makeText(this@MainActivity, it, android.widget.Toast.LENGTH_LONG).show()
                recorder.clearSaved()
            }
        }
        val fieldSaved by field.saved.collectAsState()
        LaunchedEffect(fieldSaved) {
            fieldSaved?.let {
                android.widget.Toast.makeText(this@MainActivity, it, android.widget.Toast.LENGTH_LONG).show()
                field.clearSaved()
            }
        }
        val fieldShare by field.share.collectAsState()
        LaunchedEffect(fieldShare) {
            fieldShare?.let { u ->
                field.clearShare()
                try { startActivity(field.shareIntent(u)) } catch (_: Exception) {}
            }
        }
        LaunchedEffect(tab) { engine.wantList = tab == 1; if (tab == 1) engine.refreshList() }
        LaunchedEffect(muted) { audio.muted = muted }
        LaunchedEffect(volume) { audio.volume = volume }
        val full = fullscreen && tab == 0
        LaunchedEffect(full) { immersive(full) }

        fun setCompass(on: Boolean) {
            compassOn = on
            prefs.edit().putBoolean("compass", on).apply()
            if (on) compass.start() else compass.stop()
        }

        // Landscape: the tabs go to a slim rail on the side, the height is for the plot
        val landscape = LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE
        ScreenGuard(guardMin, st, detail, hidden = shot) {
        Scaffold(
            containerColor = Bg,
            topBar = {
                if (BuildConfig.SELF_UPDATE && !full && !updDismissed) UpdateBanner(upd, onUpdate = { updater.install(it) }, onInstall = { updater.openHeld() }, onDismiss = { updDismissed = true })
            },
            bottomBar = {
                if (!full && !landscape) NavigationBar {
                    NavigationBarItem(selected = tab == 0, onClick = { tab = 0 }, icon = { Icon(Icons.Filled.Radio, null) }, label = { Text("Receiver") })
                    NavigationBarItem(selected = tab == 1, onClick = { tab = 1 }, icon = { Icon(Icons.Filled.SatelliteAlt, null) }, label = { Text("Satellites") })
                    NavigationBarItem(selected = tab == 2, onClick = { tab = 2 }, icon = { Icon(Icons.Filled.Settings, null) }, label = { Text("Settings") })
                }
            },
        ) { pad ->
            Row(Modifier.fillMaxSize().padding(pad)) {
            if (!full && landscape) {
                NavigationRail(containerColor = Panel) {
                    NavigationRailItem(selected = tab == 0, onClick = { tab = 0 }, icon = { Icon(Icons.Filled.Radio, null) }, label = { Text("Receiver") })
                    NavigationRailItem(selected = tab == 1, onClick = { tab = 1 }, icon = { Icon(Icons.Filled.SatelliteAlt, null) }, label = { Text("Satellites") })
                    NavigationRailItem(selected = tab == 2, onClick = { tab = 2 }, icon = { Icon(Icons.Filled.Settings, null) }, label = { Text("Settings") })
                }
            }
            Box(Modifier.weight(1f).fillMaxHeight()) {
                when (tab) {
                    0 -> ReceiverScreen(
                        // no lab console (PIN, addresses) in screenshots: they go into public reports
                        st = if (shot) st.copy(lab = null) else st, sstvPic = sstvPic, geoscanPic = geoscanPic, detail = detail, pose = pose, compassOn = compassOn, radarOn = radarOn, muted = muted,
                        volume = volume,
                        onVolume = { volume = it; muted = false; prefs.edit().putFloat("volume", it).apply() },
                        fullscreen = full,
                        onFullscreen = { fullscreen = it; prefs.edit().putBoolean("fullscreen", it).apply() },
                        onPlay = { if (st.running) engine.stop() else engine.start() },
                        onMute = { muted = !muted },
                        onTune = { engine.tuneSmooth(it) },
                        onSelectSat = { n, tx -> engine.select(n, tx) },
                        onCenter = { engine.centerSmooth(it) },
                        onMode = { engine.mode(it) },
                        onDecimation = { engine.decimation(it) },
                        onRate = { engine.decimation(1); engine.rate(it) },
                        onRecord = { recorder.toggle(st.recording != null) },
                        onField = { field.toggle(st.field != null) },
                        onCompass = { setCompass(!compassOn) },
                        onNotch = { f -> if (st.rfi.manual.any { kotlin.math.abs(it - f) < 2_000.0 }) engine.notchRemove(f) else engine.notchAdd(f) },
                    )
                    1 -> SatScreen(list, detail, engine, radarOn) {
                        radarOn = it
                        prefs.edit().putBoolean("radar", it).apply()
                    }
                    else -> SettingsScreen(
                        st = st, engine = engine, updater = updater, compassOn = compassOn, onCompass = { setCompass(it) }, gpsInfo = gpsInfo,
                        onFollowGps = { on ->
                            engine.followGps(on)
                            if (on) {
                                if (hasLocation()) gps.start()
                                else askLocation.launch(arrayOf(Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION))
                            } else gps.stop()
                        },
                        guardMin = guardMin,
                        onGuard = { guardMin = it; prefs.edit().putInt("guard_min", it).apply() },
                    )
                }
            }
            }
        }
        }
        error?.let { e ->
            AlertDialog(
                onDismissRequest = { engine.clearError() },
                confirmButton = { TextButton(onClick = { engine.clearError() }) { Text("OK") } },
                text = { Text(e) },
            )
        }
    }

    /** The spectrum and waterfall are a SurfaceView: a separate layer that a copy of the window lacks */
    private fun findSurface(v: android.view.View): android.view.SurfaceView? = when {
        v is android.view.SurfaceView && v.isShown && v.width > 0 && v.holder.surface.isValid -> v
        v is android.view.ViewGroup -> (0 until v.childCount).firstNotNullOfOrNull { findSurface(v.getChildAt(it)) }
        else -> null
    }

    /**
     * Copy the screen to a JPEG for the lab link and the field test (API 26+ PixelCopy), then call
     * [done]: the plot's surface first, then the window over it (transparent where the plot shows).
     */
    private fun grabScreen(out: java.io.File, done: () -> Unit) {
        val v = window.decorView
        if (v.width <= 0 || v.height <= 0) { done(); return }
        val argb = android.graphics.Bitmap.Config.ARGB_8888
        val win = android.graphics.Bitmap.createBitmap(v.width, v.height, argb)
        val main = android.os.Handler(android.os.Looper.getMainLooper())
        val ok = android.view.PixelCopy.SUCCESS

        fun save(plot: android.graphics.Bitmap?, x: Float, y: Float) {
            Thread {
                try {
                    val all = android.graphics.Bitmap.createBitmap(win.width, win.height, argb)
                    val c = android.graphics.Canvas(all)
                    c.drawColor(android.graphics.Color.BLACK)
                    plot?.let { c.drawBitmap(it, x, y, null) }
                    c.drawBitmap(win, 0f, 0f, null)
                    val tmp = java.io.File(out.parentFile, out.name + ".tmp")
                    tmp.outputStream().use { all.compress(android.graphics.Bitmap.CompressFormat.JPEG, 80, it) }
                    tmp.renameTo(out)
                    all.recycle()
                } catch (_: Exception) {
                } finally {
                    plot?.recycle()
                    win.recycle()
                    done()
                }
            }.start()
        }

        fun plotThenSave() {
            val sv = findSurface(v) ?: return save(null, 0f, 0f)
            val plot = android.graphics.Bitmap.createBitmap(sv.width, sv.height, argb)
            val at = IntArray(2).also { sv.getLocationInWindow(it) }
            try {
                android.view.PixelCopy.request(sv, plot, { r -> save(if (r == ok) plot else null, at[0].toFloat(), at[1].toFloat()) }, main)
            } catch (_: Exception) {
                save(null, 0f, 0f)
            }
        }

        try {
            android.view.PixelCopy.request(window, win, { r -> if (r == ok) plotThenSave() else { win.recycle(); done() } }, main)
        } catch (_: Exception) {
            done()
        }
    }
}
