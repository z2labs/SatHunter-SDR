package io.z2labs.sathunter.ui

import android.content.res.Configuration
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.IntOffset
import kotlin.math.roundToInt
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.filled.FiberManualRecord
import androidx.compose.material.icons.filled.Fullscreen
import androidx.compose.material.icons.filled.StopCircle
import androidx.compose.material.icons.filled.FullscreenExit
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import io.z2labs.sathunter.Pose
import io.z2labs.sathunter.SatDetail
import io.z2labs.sathunter.Status
import io.z2labs.sathunter.WaterfallView
import kotlinx.coroutines.delay
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow

private val MODES = listOf("NFM", "WFM", "AM", "USB", "LSB", "CW")
private val Glass = Color(0xB30A0F16)

@Composable
fun ReceiverScreen(
    st: Status,
    sstvPic: android.graphics.Bitmap? = null, geoscanPic: android.graphics.Bitmap? = null,
    detail: SatDetail?,
    pose: Pose,
    compassOn: Boolean,
    radarOn: Boolean,
    muted: Boolean,
    volume: Float,
    onVolume: (Float) -> Unit,
    fullscreen: Boolean,
    onFullscreen: (Boolean) -> Unit,
    onPlay: () -> Unit,
    onMute: () -> Unit,
    onTune: (Double) -> Unit,
    /** A tap on a satellite label on the spectrum: select that satellite and downlink */
    onSelectSat: (Long, String) -> Unit = { _, _ -> },
    onCenter: (Double) -> Unit,
    onMode: (String) -> Unit,
    onDecimation: (Int) -> Unit,
    onRate: (Double) -> Unit = {},
    onRecord: () -> Unit,
    onField: () -> Unit = {},
    onCompass: () -> Unit,
    /** A long press on the spectrum: a manual notch there (or remove the one next to it) */
    onNotch: (Double) -> Unit = {},
) {
    var viewLo by remember { mutableFloatStateOf(0f) }
    var viewHi by remember { mutableFloatStateOf(1f) }
    var radarLarge by remember { mutableStateOf(false) }
    var mapOpen by remember { mutableStateOf(false) }
    // Spectrum / waterfall split, dragged with the handle on the divider, kept between runs
    val prefs = LocalContext.current.getSharedPreferences("ui", android.content.Context.MODE_PRIVATE)
    var split by remember { mutableFloatStateOf(prefs.getFloat("split", 0.32f).coerceIn(0.12f, 0.75f)) }
    var areaH by remember { mutableIntStateOf(1) }
    var waterfall by remember { mutableStateOf<WaterfallView?>(null) }
    val stNow by rememberUpdatedState(st)
    // Shown centre frequency: while dragging it follows the finger at once (the hardware
    // catches up a moment later; the waterfall places each row by its own centre)
    var dragCenter by remember { mutableStateOf<Double?>(null) }
    var dragAt by remember { mutableLongStateOf(0L) }
    LaunchedEffect(dragAt) {
        delay(1500)
        dragCenter = null
    }
    val shownCenter = dragCenter ?: st.centerHz
    val shownCenterNow by rememberUpdatedState(shownCenter)
    val shownVfo = if (st.centerTuning) shownCenter else st.vfoHz
    LaunchedEffect(viewLo, viewHi, waterfall, shownCenter, st.specRate) {
        waterfall?.renderer?.let {
            it.viewLo = viewLo
            it.viewHi = viewHi
            it.dispCenter = shownCenter
            it.dispRate = st.specRate
        }
    }
    LaunchedEffect(split, waterfall) { waterfall?.renderer?.spectrumFraction = split }
    fun moveCenter(hz: Double) {
        dragCenter = hz
        dragAt = System.currentTimeMillis()
        onCenter(hz)
    }
    val tuneTo: (Double) -> Unit = { if (st.centerTuning) moveCenter(it) else onTune(it) }
    // Level readout on the spectrum (tap or long press there): the frequency probed, cleared
    // after a while
    var probeHz by remember { mutableStateOf<Double?>(null) }
    var probeAt by remember { mutableLongStateOf(0L) }
    LaunchedEffect(probeAt) {
        delay(8000)
        probeHz = null
    }
    // Full screen: the floating controls fade out after a few seconds and come back on a touch
    var lastTouch by remember { mutableLongStateOf(System.currentTimeMillis()) }
    var controlsVisible by remember { mutableStateOf(true) }
    // Landscape: a phone is ~360 dp high, the stacked bars left almost nothing for the plot.
    // There the controls float over the waterfall, translucent, and dim when not touched.
    val landscape = LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE
    val overlay = fullscreen || landscape
    LaunchedEffect(lastTouch, overlay) {
        controlsVisible = true
        if (overlay) {
            delay(if (fullscreen) 4000 else 5000)
            controlsVisible = false
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (!overlay) TopBar(st, detail, shownVfo, muted, onMute, volume, onVolume, onPlay, onRecord, onField, tuneTo) { onFullscreen(true) }

        Box(
            Modifier.weight(1f).fillMaxWidth().onSizeChanged { areaH = it.height.coerceAtLeast(1) }.pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        awaitPointerEvent(PointerEventPass.Initial)
                        lastTouch = System.currentTimeMillis()
                    }
                }
            }
        ) {
            AndroidView(factory = { ctx -> WaterfallView(ctx).also { waterfall = it } }, modifier = Modifier.fillMaxSize())
            val measurer = rememberTextMeasurer()
            Canvas(
                Modifier.fillMaxSize()
                    .pointerInput(Unit) {
                        detectTapGestures(
                            onLongPress = { p ->
                                val u = viewLo + p.x / size.width * (viewHi - viewLo)
                                val f = shownCenterNow + (u - 0.5) * stNow.specRate
                                if (p.y < size.height * split) {
                                    // Long press on the spectrum: level readout only, no tuning
                                    probeHz = f
                                    probeAt = System.currentTimeMillis()
                                } else {
                                    // Long press on the waterfall: add (or remove) a notch there
                                    onNotch(f)
                                }
                            },
                        ) { p ->
                            val s = stNow
                            val u = viewLo + p.x / size.width * (viewHi - viewLo)
                            var f = shownCenterNow + (u - 0.5) * s.specRate
                            // A tap on or next to a satellite label selects that satellite and
                            // downlink (tracking, Doppler, demodulator and decoder from SatNOGS);
                            // on the satellite already selected it tunes exactly onto the downlink
                            val hzPerPx = (viewHi - viewLo) * s.specRate / size.width
                            val near = (if (p.y < 70.dp.toPx()) 40.dp.toPx() else 16.dp.toPx()) * hzPerPx
                            val m = s.markers.minByOrNull { kotlin.math.abs(it.freq - f) }?.takeIf { kotlin.math.abs(it.freq - f) < near }
                            if (m != null && !m.selected && m.tx.isNotEmpty()) {
                                onSelectSat(m.norad, m.tx)
                                return@detectTapGestures
                            }
                            if (m != null) f = m.freq
                            // A tap on the spectrum part also reads out the level there
                            if (p.y < size.height * split) {
                                probeHz = f
                                probeAt = System.currentTimeMillis()
                            } else {
                                probeHz = null
                            }
                            if (s.centerTuning) moveCenter(f) else onTune(f)
                        }
                    }
                    .pointerInput(Unit) {
                        detectTransformGestures { centroid, pan, zoom, _ ->
                            val s = stNow
                            val span = viewHi - viewLo
                            if (zoom != 1f) {
                                // Zoom around the fingers, between the full span and 1/64 of it
                                val cu = viewLo + centroid.x / size.width * span
                                val ns = (span / zoom).coerceIn(1f / 64f, 1f)
                                val lo = (cu - (cu - viewLo) * ns / span).coerceIn(0f, 1f - ns)
                                viewLo = lo
                                viewHi = lo + ns
                            } else if (pan.x != 0f) {
                                // Drag sweeps the frequency axis (the VFO marker stays put on its
                                // frequency): first the zoomed view slides inside the captured
                                // span, past its edges the receiver's centre follows the finger.
                                val du = -pan.x / size.width * span
                                val lo = (viewLo + du).coerceIn(0f, 1f - span)
                                val rest = du - (lo - viewLo)
                                viewLo = lo
                                viewHi = lo + span
                                if (rest != 0f) moveCenter(shownCenterNow + rest.toDouble() * s.specRate)
                            }
                        }
                    }
            ) {
                val s = st
                val w = size.width
                val vfo = shownVfo
                val specH = size.height * split
                fun x(hz: Double): Float = ((((hz - shownCenter) / s.specRate + 0.5) - viewLo) / (viewHi - viewLo) * w).toFloat()
                val half = s.bw / 2
                val (a, b) = when (s.mode) {
                    "USB" -> Pair(vfo, vfo + s.bw)
                    "LSB" -> Pair(vfo - s.bw, vfo)
                    else -> Pair(vfo - half, vfo + half)
                }
                val xa = x(a)
                val xb = max(x(b), xa + 2f)
                // The channel is a faint band; the VFO itself only a red marker on the top edge of
                // the spectrum and short ticks at the waterfall's edges: nothing on top of the signal
                // (a CW carrier right on the VFO was hidden under the old full-height red line)
                drawRect(Color(0x26FFFFFF), Offset(xa, 0f), Size(xb - xa, specH))
                drawLine(Color(0x66FFFFFF), Offset(xa, specH), Offset(xa, size.height), 1f)
                drawLine(Color(0x66FFFFFF), Offset(xb, specH), Offset(xb, size.height), 1f)
                val xv = x(vfo)
                val tri = 7.dp.toPx()
                drawPath(
                    androidx.compose.ui.graphics.Path().apply { moveTo(xv - tri, 0f); lineTo(xv + tri, 0f); lineTo(xv, tri * 1.4f); close() },
                    Color(0xFFFF4A3A),
                )
                drawLine(Color(0xFFFF4A3A), Offset(xv, specH), Offset(xv, specH + 6.dp.toPx()), 2.dp.toPx())
                drawLine(Color(0xFFFF4A3A), Offset(xv, size.height - 6.dp.toPx()), Offset(xv, size.height), 2.dp.toPx())
                // Frequency scale along the bottom of the spectrum
                val f0 = shownCenter + (viewLo - 0.5) * s.specRate
                val f1 = shownCenter + (viewHi - 0.5) * s.specRate
                val spanHz = max(1.0, f1 - f0)
                val raw = spanHz / 5
                val mag = 10.0.pow(floor(log10(raw)))
                val step = listOf(1.0, 2.0, 5.0, 10.0).map { it * mag }.first { it >= raw }
                var f = (floor(f0 / step) + 1) * step
                val style = TextStyle(fontSize = 11.sp, color = Color(0xFFB4C0CC))
                while (f < f1) {
                    val px = x(f)
                    drawLine(Color(0x55FFFFFF), Offset(px, specH - 6.dp.toPx()), Offset(px, specH), 1f)
                    val m = measurer.measure(fmtMhz(f, if (step < 1e4) 4 else 3), style)
                    val tx = min(max(0f, px - m.size.width / 2f), w - m.size.width)
                    drawText(m, topLeft = Offset(tx, specH - 6.dp.toPx() - m.size.height))
                    f += step
                }
                // Level scale: dB over the noise floor of the spectrum line (the renderer's auto
                // range sets the vertical scale, so the scale follows it), grid every 10 dB
                // (20 dB on a short plot), the noise floor as a dashed line
                val rnd = waterfall?.renderer
                val nf = rnd?.noiseDb ?: Float.NaN
                if (rnd != null && !nf.isNaN()) {
                    val lo = rnd.rangeLo
                    val dbSpan = max(1f, rnd.rangeHi - lo)
                    val top = rnd.plotTop
                    fun yDb(v: Float): Float = specH * (1f - top * ((v - lo) / dbSpan))
                    val gridStyle = TextStyle(fontSize = 9.sp, color = Color(0xB3B4C0CC))
                    val stepDb = if (specH < 120.dp.toPx() || dbSpan > 90f) 20 else 10
                    var k = stepDb
                    while (true) {
                        val py = yDb(nf + k)
                        if (py < 14.dp.toPx()) break
                        drawLine(Color(0x1FFFFFFF), Offset(0f, py), Offset(w, py), 1f)
                        val t = measurer.measure("+$k dB", gridStyle)
                        drawText(t, topLeft = Offset(w - t.size.width - 4.dp.toPx(), py - t.size.height))
                        k += stepDb
                    }
                    val pn = yDb(nf)
                    if (pn in 0f..specH) {
                        drawLine(
                            Accent.copy(alpha = 0.45f), Offset(0f, pn), Offset(w, pn), 1.dp.toPx(),
                            pathEffect = androidx.compose.ui.graphics.PathEffect.dashPathEffect(floatArrayOf(3.dp.toPx(), 4.dp.toPx())),
                        )
                        val t = measurer.measure("noise %.0f dBFS".format(nf), gridStyle.copy(color = Accent.copy(alpha = 0.85f)))
                        val tl = Offset(w - t.size.width - 6.dp.toPx(), pn - t.size.height - 1.dp.toPx())
                        drawRoundRect(Color(0x990A0F16), tl - Offset(2.dp.toPx(), 0f), Size(t.size.width + 4.dp.toPx(), t.size.height.toFloat()), androidx.compose.ui.geometry.CornerRadius(3.dp.toPx()))
                        drawText(t, topLeft = tl)
                    }
                }
                // Satellites in the span (from the predictions and the downlink list, Doppler
                // included): a dashed line through spectrum and waterfall, a label on top. Labels
                // go into up to four lanes so close ones do not overlap.
                val dash = androidx.compose.ui.graphics.PathEffect.dashPathEffect(floatArrayOf(6.dp.toPx(), 5.dp.toPx()))
                val lanes = FloatArray(4) { -1e9f }
                val labelStyle = TextStyle(fontSize = 10.sp, fontWeight = FontWeight.SemiBold)
                for (m in s.markers.sortedBy { it.freq }) {
                    val c = if (m.selected) Up else SatYellow
                    if (m.high > m.low) {
                        val la = x(m.low)
                        val lb = x(m.high)
                        if (lb > 0 && la < w) drawRect(c.copy(alpha = 0.10f), Offset(la, 0f), Size(max(2f, lb - la), size.height))
                    }
                    val px = x(m.freq)
                    if (px < -50f || px > w + 50f) continue
                    drawLine(c.copy(alpha = 0.55f), Offset(px, 0f), Offset(px, size.height), 1.2.dp.toPx(), pathEffect = dash)
                    // Name and mode in the satellite's colour, the elevation with a rising / setting
                    // arrow in the colour of where it is in its pass (green after AOS, yellow at
                    // the top, red before LOS), and a small sky arc with the satellite on it
                    val hasPass = m.frac >= 0.0
                    val pc = if (hasPass) passColor(m.frac) else c
                    val txt = measurer.measure(
                        buildAnnotatedString {
                            withStyle(SpanStyle(color = c)) { append("${m.name.take(12)} ${m.mode} ") }
                            withStyle(SpanStyle(color = pc)) { append("%.0f°%s".format(m.el, if (m.rising) "↑" else "↓")) }
                        },
                        labelStyle,
                    )
                    val gw = if (hasPass) 13.dp.toPx() else 0f
                    val gap = if (hasPass) 3.dp.toPx() else 0f
                    val lw = gw + gap + txt.size.width + 6.dp.toPx()
                    val left = min(max(0f, px - lw / 2), w - lw)
                    val lane = lanes.indexOfFirst { it < left - 2.dp.toPx() }
                    if (lane < 0) continue
                    lanes[lane] = left + lw
                    val top = 2.dp.toPx() + lane * (txt.size.height + 3.dp.toPx())
                    drawRoundRect(Color(0xCC0A0F16), Offset(left, top), Size(lw, txt.size.height.toFloat()), androidx.compose.ui.geometry.CornerRadius(4.dp.toPx()))
                    if (hasPass) passGauge(Offset(left + 3.dp.toPx(), top + txt.size.height - gw / 2f - 2.dp.toPx()), gw, m.frac)
                    drawText(txt, topLeft = Offset(left + 3.dp.toPx() + gw + gap, top))
                }
                // Readout at the probed frequency (on top of the labels): the highest level within a
                // few pixels, in dB over the noise floor
                if (rnd != null && !nf.isNaN()) {
                    val lo = rnd.rangeLo
                    val dbSpan = max(1f, rnd.rangeHi - lo)
                    val top = rnd.plotTop
                    fun yDb(v: Float): Float = specH * (1f - top * ((v - lo) / dbSpan))
                    probeHz?.let { hz ->
                        val px = x(hz)
                        if (px in 0f..w) {
                            val du = 6.dp.toPx() / w * (viewHi - viewLo)
                            val u = (hz - shownCenter) / s.specRate + 0.5
                            val lv = rnd.levelAt(u - du, u + du)
                            if (!lv.isNaN()) {
                                val py = yDb(lv.coerceIn(lo, lo + dbSpan / top)).coerceIn(0f, specH)
                                drawLine(Color(0x99FFFFFF), Offset(px, py), Offset(px, specH), 1.dp.toPx())
                                drawCircle(Color.White, 3.dp.toPx(), Offset(px, py))
                                val txt = measurer.measure(
                                    "%+.0f dB over noise · %.0f dBFS · %s MHz".format(lv - nf, lv, fmtMhz(hz, 4)),
                                    TextStyle(fontSize = 11.sp, fontWeight = FontWeight.SemiBold, color = Color.White),
                                )
                                val bw = txt.size.width + 8.dp.toPx()
                                val bh = txt.size.height + 2.dp.toPx()
                                val bx = min(max(0f, px - bw / 2), w - bw)
                                val boxY = (py - bh - 6.dp.toPx()).coerceAtLeast(0f).let { if (it < 2f && py < bh + 8.dp.toPx()) py + 8.dp.toPx() else it }
                                drawRoundRect(Color(0xE60A0F16), Offset(bx, boxY), Size(bw, bh), androidx.compose.ui.geometry.CornerRadius(4.dp.toPx()))
                                drawText(txt, topLeft = Offset(bx + 4.dp.toPx(), boxY + 1.dp.toPx()))
                            }
                        }
                    }
                }
                // Decimated span: the outer 8 % on each side is not alias-free (the decimation
                // filter keeps the central 84 %), shade it so an alias is not taken for a signal
                if (s.decimation > 1) {
                    val edgeL = x(shownCenter - 0.42 * s.specRate)
                    val edgeR = x(shownCenter + 0.42 * s.specRate)
                    val shade = Color(0x8C05080C)
                    if (edgeL > 0f) drawRect(shade, Offset(0f, 0f), Size(edgeL, size.height))
                    if (edgeR < w) drawRect(shade, Offset(edgeR, 0f), Size(w - edgeR, size.height))
                }
                // Divider between spectrum and waterfall
                drawRect(Color(0xFF0A0E14), Offset(0f, specH - 1.5.dp.toPx()), Size(w, 3.dp.toPx()))
                drawLine(Color(0xFF6B7F95), Offset(0f, specH), Offset(w, specH), 1.5.dp.toPx())
            }

            // Handle in the middle of the divider: drag up / down to share the height
            Box(
                Modifier
                    .align(Alignment.TopCenter)
                    .offset { IntOffset(0, (areaH * split).roundToInt() - 16.dp.roundToPx()) }
                    .size(88.dp, 32.dp)
                    .pointerInput(Unit) {
                        detectVerticalDragGestures(
                            onDragEnd = { prefs.edit().putFloat("split", split).apply() },
                        ) { c, dy ->
                            c.consume()
                            split = (split + dy / areaH).coerceIn(0.12f, 0.75f)
                        }
                    },
                contentAlignment = Alignment.Center,
            ) {
                Box(
                    Modifier.size(52.dp, 16.dp).background(Color(0xFF2A3644), RoundedCornerShape(8.dp)),
                    contentAlignment = Alignment.Center,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        repeat(2) { Box(Modifier.size(26.dp, 2.dp).background(Color(0xFFB4C0CC), RoundedCornerShape(1.dp))) }
                    }
                }
            }

            if (overlay) {
                // Floating frequency, transport and modes over the waterfall: full screen hides
                // them after a while, landscape only dims them (they stay where the hand expects)
                Floating(controlsVisible, hide = fullscreen, Modifier.align(if (fullscreen) Alignment.TopCenter else Alignment.TopEnd)) {
                    Column(
                        Modifier.padding(top = 6.dp, end = if (fullscreen) 0.dp else 6.dp).width(if (fullscreen) 320.dp else 300.dp)
                            .background(GlassLight, RoundedCornerShape(14.dp)).padding(horizontal = 8.dp, vertical = 4.dp),
                    ) {
                        FrequencyDisplay(shownVfo, tuneTo, Modifier.fillMaxWidth(), tubeHeight = if (fullscreen) 44.dp else 36.dp)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Box(Modifier.weight(1f)) { LevelLine(st, short = true) }
                            Volume(muted, onMute, volume, onVolume, Modifier.width(if (fullscreen) 120.dp else 100.dp))
                            RecordButton(st, onRecord, Modifier.size(36.dp))
                            PlayButton(st, onPlay, Modifier.size(36.dp))
                            if (!fullscreen) {
                                IconButton(onClick = { onFullscreen(true) }, modifier = Modifier.size(36.dp)) {
                                    Icon(Icons.Filled.Fullscreen, contentDescription = "Full screen")
                                }
                            }
                        }
                        // Field test in landscape / full screen too (portrait has it in the top bar)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            FieldButton(st, onField)
                            Box(Modifier.weight(1f)) {
                                st.field?.let { FieldLine(it) } ?: st.recording?.let { RecLine(it) }
                            }
                        }
                        PassClock(detail, Modifier.padding(bottom = 2.dp))
                    }
                }
            }
            if (fullscreen) {
                // Leaving full screen: its own big button in the corner, away from the others
                Fade(controlsVisible, Modifier.align(Alignment.TopEnd)) {
                    FilledIconButton(
                        onClick = { onFullscreen(false) },
                        modifier = Modifier.padding(8.dp).size(60.dp),
                        colors = IconButtonDefaults.filledIconButtonColors(containerColor = Glass),
                    ) { Icon(Icons.Filled.FullscreenExit, "Exit full screen", Modifier.size(36.dp)) }
                }
            }
            if (overlay) {
                Floating(controlsVisible, hide = fullscreen, Modifier.align(Alignment.BottomCenter)) {
                    if (landscape) {
                        // one row: span and modes side by side
                        Row(
                            Modifier.fillMaxWidth(0.96f).padding(bottom = 6.dp).background(GlassLight, RoundedCornerShape(14.dp)),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            DecimationRow(st, onDecimation, onRate, Modifier.weight(0.45f))
                            ModeRow(st, onMode, Modifier.weight(0.55f))
                        }
                    } else {
                        Column(Modifier.padding(bottom = 8.dp).background(GlassLight, RoundedCornerShape(14.dp))) {
                            DecimationRow(st, onDecimation, onRate, Modifier)
                            ModeRow(st, onMode, Modifier)
                        }
                    }
                }
            }

            // Panels over the waterfall fold into one-line chips (folded by default), so they do not
            // hide the signals; a tap opens them
            st.lab?.let { l ->
                Fold(
                    "lab", "LAB", if (l.total > 0) "${l.phase} ${l.step}/${l.total}" else l.phase, Color(0xFFFFC83C),
                    Modifier.align(Alignment.BottomStart).padding(start = 6.dp, bottom = if (overlay) 64.dp else 6.dp),
                ) { LabConsole(l) }
            }
            if (st.sstv.on) {
                Fold(
                    "sstv", "SSTV", st.sstv.mode?.let { "$it ${st.sstv.rows}/${st.sstv.height}" } ?: "waiting · ${st.sstv.count} pictures", SatYellow,
                    Modifier.align(Alignment.CenterEnd).padding(end = 6.dp), alignEnd = true,
                ) { SstvPanel(st.sstv, sstvPic) }
            }
            st.geoscan.picture?.takeIf { st.geoscan.on && !st.sstv.on }?.let { p ->
                Fold(
                    "geoscan", "PICTURE", "${p.sat} · ${p.parts}/${p.total ?: "?"} parts", SatYellow,
                    Modifier.align(Alignment.CenterEnd).padding(end = 6.dp), alignEnd = true,
                ) { PicturePanel("${p.sat} picture ${p.file}  ${p.parts}/${p.total ?: "?"} parts", geoscanPic) }
            }
            if (st.wholeBand.on) {
                val band = st.aprs.frames.filter { it.band }
                Fold(
                    "band", "WHOLE BAND", "${st.wholeBand.count} frames" + (if (st.wholeBand.open > 0) " · ${st.wholeBand.open} signals" else ""), SatYellow,
                    Modifier.align(Alignment.CenterStart).padding(start = 6.dp),
                ) {
                    AprsPanel(
                        st.aprs.copy(count = st.wholeBand.count, countSat = st.wholeBand.count, frames = band), plugin = emptyList(),
                        groundHz = null, title = "WHOLE BAND", listening = "listening for other satellites in the whole span...", extra = null,
                    )
                }
            }
            if (st.aprs.on || st.fsk.on || st.lora.on || st.smog.on || st.bpsk.on || st.ax100.on || st.usp.on || st.geoscan.on || st.special.on) {
                val others = st.aprs.on || st.fsk.on
                val burst = st.ax100.on || st.geoscan.on || st.special.on
                val loraOnly = st.lora.on && !others && !st.smog.on && !st.bpsk.on && !burst && !st.usp.on
                val smogOnly = st.smog.on && !others && !st.lora.on && !st.bpsk.on && !burst && !st.usp.on
                val uspOnly = st.usp.on && !others && !st.lora.on && !st.smog.on && !st.bpsk.on && !burst
                // BPSK / AX100 / Geoscan alone: their own title and "listening" line
                val satOnly = (st.bpsk.on || burst) && !others && !st.lora.on && !st.smog.on && !st.usp.on
                // Only the selected satellite's frames: the last one's must not show under this one
                val sel = detail?.norad ?: 0L
                val hereFrames = if (st.groundAprs) st.aprs.copy(countSat = st.aprs.count)
                    else st.aprs.copy(count = st.aprs.countSat, frames = st.aprs.frames.filter { it.sat == sel && !it.band })
                val satLabel = listOfNotNull(st.bpsk.takeIf { it.on }?.label, st.ax100.takeIf { it.on }?.label, st.geoscan.takeIf { it.on }?.label, st.special.takeIf { it.on }?.label).joinToString("+")
                Fold(
                    "aprs",
                    when {
                        st.groundAprs -> "APRS %.3f".format(st.groundAprsHz / 1e6)
                        loraOnly -> "LoRa ${st.lora.label}"
                        smogOnly -> st.smog.label
                        satOnly -> satLabel
                        st.bpsk.on || burst -> "AX.25+$satLabel"
                        uspOnly -> st.usp.label
                        st.usp.on -> "AX.25+${st.usp.label}"
                        st.lora.on -> "AX.25+LoRa"
                        st.smog.on -> "AX.25+${st.smog.label}"
                        st.aprs.on && st.fsk.on -> "AX.25 1k2+${st.fsk.label}"
                        st.fsk.on -> "${st.fsk.label} FSK"
                        else -> "APRS"
                    },
                    if (loraOnly) {
                        when {
                            !st.lora.rateOk -> "sample rate too low"
                            else -> "${st.lora.count} frames" + (if (st.lora.badCrc > 0) " · ${st.lora.badCrc} bad CRC" else "") +
                                (st.lora.lastSnr?.let { " · SNR %.1f dB".format(it) } ?: "")
                        }
                    } else {
                        "${hereFrames.countSat} frames" + (hereFrames.frames.lastOrNull()?.src?.takeIf { it.isNotEmpty() }?.let { " · $it" } ?: "")
                    },
                    Color(0xFFFFC857),
                    Modifier.align(Alignment.BottomEnd).padding(end = 6.dp, bottom = if (overlay) 64.dp else 6.dp), alignEnd = true,
                ) {
                    AprsPanel(
                        hereFrames, plugin = if (st.pluginsOn && !smogOnly && !uspOnly && !burst) st.plugins else emptyList(), pins = mapPins(st).size, onMap = { mapOpen = true },
                        groundHz = if (st.groundAprs) st.groundAprsHz else null,
                        title = if (loraOnly) "LoRa ${st.lora.label}" else if (smogOnly) st.smog.label else if (uspOnly) st.usp.label else if (satOnly) satLabel else if (st.fsk.on && !st.aprs.on) "${st.fsk.label} FSK" else "APRS",
                        listening = when {
                            loraOnly && !st.lora.rateOk -> "the receiver's sample rate is below the LoRa bandwidth: use an RTL-SDR or a HackRF"
                            loraOnly -> "listening (LoRa ${st.lora.label}, CR 4/${st.lora.cr + 4}, sync word 0x12)..."
                            smogOnly -> "listening (NFM, ${st.smog.name}: 1k25 / 2k5 / 5k / 12k5)..."
                            uspOnly -> "listening (NFM, USP: 1k2 / 2k4 / 4k8 / 9k6)..."
                            st.fsk.on && !st.aprs.on -> "listening (${st.fsk.label} FSK, G3RUH AX.25)..."
                            satOnly && st.bpsk.on -> "listening (${st.bpsk.label}, ${st.bpsk.framingName})" +
                                (if (st.bpsk.locked) " · carrier %+.0f Hz".format(st.bpsk.carrierHz) else "") + "..."
                            satOnly && st.geoscan.on -> "listening (${st.geoscan.label} bursts, CRC)..."
                            satOnly && st.special.on -> "listening (${st.special.label} Bd)..."
                            satOnly -> "listening (${st.ax100.label} bursts, ASM + Golay, RS)..."
                            else -> "listening (NFM, AFSK 1200)..."
                        },
                        extra = when {
                            st.lora.on && (st.lora.badCrc > 0 || st.lora.badHeader > 0) -> "LoRa: ${st.lora.badCrc} bad CRC, ${st.lora.badHeader} bad header"
                            st.smog.on && (st.smog.bad > 0 || st.smog.signals > 0) -> "${st.smog.name}: ${st.smog.count} ok, ${st.smog.bad} failed, ${st.smog.signals} signalling"
                            st.usp.on && st.usp.bad > 0 -> "USP: ${st.usp.count} ok, ${st.usp.bad} failed (RS)"
                            st.bpsk.on && (st.bpsk.bad > 0 || st.bpsk.locked) ->
                                "${st.bpsk.label}: ${st.bpsk.count} ok, ${st.bpsk.bad} failed" + (if (st.bpsk.locked) " · carrier %+.0f Hz".format(st.bpsk.carrierHz) else "")
                            st.ax100.on && st.ax100.bursts > 0 -> "${st.ax100.label}: ${st.ax100.bursts} bursts, ${st.ax100.count} frames, ${st.ax100.bad} failed"
                            st.geoscan.on && st.geoscan.bursts > 0 -> "${st.geoscan.label}: ${st.geoscan.bursts} bursts, ${st.geoscan.count} frames, ${st.geoscan.bad} failed" +
                                (st.geoscan.telemetry?.let { "\n" + it } ?: "")
                            else -> null
                        },
                    )
                }
            }
            if (mapOpen) MapDialog(st, if (st.groundAprs) null else detail) { mapOpen = false }

            if (radarOn && detail != null) {
                Radar(
                    d = detail, pose = pose, compassOn = compassOn, onCompass = onCompass,
                    sizeDp = if (radarLarge) (if (landscape) 260.dp else 320.dp) else if (landscape) 150.dp else 190.dp,
                    onToggleSize = { radarLarge = !radarLarge },
                )
            }
        }

        if (!overlay) {
            DecimationRow(st, onDecimation, onRate, Modifier.fillMaxWidth().background(Panel))
            ModeRow(st, onMode, Modifier.fillMaxWidth().background(Panel))
        }
    }
}

/** Translucent, so the waterfall shows through the floating controls */
private val GlassLight = Color(0x8C0A0F16)

/** Floating controls: hidden when idle (`hide`, full screen) or only dimmed (landscape). */
@Composable
private fun Floating(visible: Boolean, hide: Boolean, modifier: Modifier, content: @Composable () -> Unit) {
    if (hide) {
        Fade(visible, modifier, content)
    } else {
        val a by animateFloatAsState(if (visible) 1f else 0.35f, label = "dim")
        Box(modifier.graphicsLayer { alpha = a }) { content() }
    }
}

/** Fade in / out (outside any layout scope, so the plain AnimatedVisibility is used). */
@Composable
private fun Fade(visible: Boolean, modifier: Modifier, content: @Composable () -> Unit) {
    AnimatedVisibility(visible = visible, modifier = modifier, enter = fadeIn(), exit = fadeOut()) { content() }
}

@Composable
private fun LevelLine(st: Status, short: Boolean = false) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text("${st.mode}  ${"%.1f".format(st.bw / 1000)} kHz", color = Dim, fontSize = 13.sp)
        Spacer(Modifier.width(8.dp))
        val lvl = ((st.levelDb + 100) / 80).toFloat().coerceIn(0f, 1f)
        LinearProgressIndicator(progress = { lvl }, modifier = Modifier.width(if (short) 50.dp else 80.dp).height(6.dp), color = Up, trackColor = Color(0xFF243040))
        if (st.timeShift != 0.0) {
            Spacer(Modifier.width(10.dp))
            Text("SIMULATED", color = SatYellow, fontSize = 12.sp)
        }
    }
}

/** IQ recording: a red dot to start (with the receiver running), a red square to stop. */
@Composable
private fun RecordButton(st: Status, onRecord: () -> Unit, modifier: Modifier = Modifier) {
    val rec = st.recording != null
    IconButton(onClick = onRecord, enabled = st.running || rec, modifier = modifier) {
        Icon(
            if (rec) Icons.Filled.StopCircle else Icons.Filled.FiberManualRecord,
            contentDescription = if (rec) "Stop IQ recording" else "Record IQ",
            tint = if (st.running || rec) Color(0xFFFF4A3A) else Dim,
        )
    }
}

/** Field test of a live pass: log + channel IQ + screenshots, zipped at the end for analysis */
@Composable
private fun FieldButton(st: Status, onField: () -> Unit) {
    val on = st.field != null
    androidx.compose.material3.TextButton(
        onClick = onField, enabled = st.running || on,
        contentPadding = androidx.compose.foundation.layout.PaddingValues(horizontal = 6.dp),
    ) {
        Text(if (on) "END TEST" else "FIELD TEST", color = if (on) Color(0xFFFFC857) else if (st.running) Accent else Dim, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun FieldLine(f: io.z2labs.sathunter.FieldRun) {
    val s = f.secs.toInt()
    Text(
        "◉ FIELD TEST %d:%02d · %.0f MB IQ · %d frames · max el %.0f°".format(s / 60, s % 60, f.iqBytes / 1_000_000.0, f.frames, f.maxEl.coerceAtLeast(0.0)),
        color = Color(0xFFFFC857), fontSize = 11.sp, fontWeight = FontWeight.SemiBold, maxLines = 1,
    )
}

@Composable
private fun RecLine(r: io.z2labs.sathunter.Rec) {
    val s = r.secs.toInt()
    val mb = r.bytes / 1_000_000.0
    val drop = if (r.dropped > 0) " · ${r.dropped} lost" else ""
    Text(
        "● REC %d:%02d · %.0f MB%s".format(s / 60, s % 60, mb, drop),
        color = Color(0xFFFF4A3A), fontSize = 11.sp, fontWeight = FontWeight.SemiBold, maxLines = 1,
    )
}

@Composable
private fun PlayButton(st: Status, onPlay: () -> Unit, modifier: Modifier = Modifier) {
    FilledIconButton(onClick = onPlay, modifier = modifier, colors = IconButtonDefaults.filledIconButtonColors(containerColor = if (st.running) Down else Accent)) {
        Icon(if (st.running) Icons.Filled.Stop else Icons.Filled.PlayArrow, contentDescription = if (st.running) "Stop" else "Start")
    }
}

@Composable
private fun TopBar(
    st: Status, detail: SatDetail?, vfo: Double, muted: Boolean, onMute: () -> Unit, volume: Float, onVolume: (Float) -> Unit,
    onPlay: () -> Unit, onRecord: () -> Unit, onField: () -> Unit, onTune: (Double) -> Unit, onFullscreen: () -> Unit,
) {
    Column(Modifier.fillMaxWidth().background(Panel).padding(start = 8.dp, end = 4.dp, top = 8.dp, bottom = 4.dp)) {
        // Nixie tubes over the full width
        FrequencyDisplay(vfo, onTune, Modifier.fillMaxWidth().padding(end = 4.dp), tubeHeight = 58.dp)
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f).padding(start = 4.dp)) {
                LevelLine(st)
                val base = when {
                    st.esp.unstable -> "The ESP32 keeps reconnecting: check its power (hub, cable). Waiting until it stays"
                    !st.running && st.devices.isEmpty() && st.source != "demo" -> "No SDR connected: plug one in, or pick Demo in Settings"
                    st.sourceStatus.isNotEmpty() -> "${st.sourceName} · ${st.sourceStatus}"
                    else -> st.sourceName
                }
                // Blocks lost because the DSP fell behind: the spectrum and audio are then not
                // what is on the air; show it instead of hiding it
                val src = if (st.dropped > 0) "$base · ${st.dropped} blocks dropped (CPU)" else base
                st.field?.let { FieldLine(it) } ?: st.recording?.let { RecLine(it) } ?: run {
                    if (src.isNotEmpty()) Text(src, color = Dim, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                RfiLine(st)
            }
            Volume(muted, onMute, volume, onVolume, Modifier.width(110.dp))
            FieldButton(st, onField)
            RecordButton(st, onRecord)
            PlayButton(st, onPlay)
            IconButton(onClick = onFullscreen) { Icon(Icons.Filled.Fullscreen, contentDescription = "Full screen") }
        }
        // The selected satellite's pass: where now is between AOS and LOS
        PassClock(detail, Modifier.padding(start = 4.dp, bottom = 2.dp))
    }
}

/** Interference suppression at work: the notches (terrestrial carriers) and the blanked share. */
@Composable
private fun RfiLine(st: Status) {
    val r = st.rfi
    if (!st.running || (r.notches.isEmpty() && r.blankedPct < 0.01)) return
    val parts = mutableListOf<String>()
    if (r.notches.isNotEmpty()) parts += "⊘ " + r.notches.joinToString(", ") { "%.3f".format(it.hz / 1e6) + if (it.manual) " (manual)" else "" } + " MHz"
    if (r.blankedPct >= 0.01) parts += "NB %.2f %%".format(r.blankedPct)
    Text(parts.joinToString(" · "), color = SatYellow, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

/** Speaker button (mute) and a volume slider. */
@Composable
private fun Volume(muted: Boolean, onMute: () -> Unit, volume: Float, onVolume: (Float) -> Unit, modifier: Modifier) {
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = onMute, modifier = Modifier.size(36.dp)) {
            Icon(
                if (muted || volume == 0f) Icons.AutoMirrored.Filled.VolumeOff else Icons.AutoMirrored.Filled.VolumeUp,
                contentDescription = "Mute", tint = if (muted) Down else Color(0xFFE3EAF2),
            )
        }
        Slider(
            value = volume, onValueChange = onVolume, valueRange = 0f..2f, modifier = Modifier.weight(1f),
            colors = SliderDefaults.colors(thumbColor = Accent, activeTrackColor = Accent),
        )
    }
}

/** The span: wider hardware rates of the source first (HackRF 20/16/10/8/4 MHz, RTL 2.4 MHz ...),
 *  then decimation 1/2/4/8 of the current rate (the hardware rate stays). */
@Composable
private fun DecimationRow(st: Status, onDecimation: (Int) -> Unit, onRate: (Double) -> Unit, modifier: Modifier) {
    if (st.source == "esp") return
    Row(
        modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically,
    ) {
        Text("Span", color = Dim, fontSize = 12.sp)
        val rates = st.rates.ifEmpty { listOf(st.rate) }.sortedDescending()
        for (r in rates) {
            FilterChip(
                selected = st.rate == r && st.decimation == 1, onClick = { if (st.rate == r) onDecimation(1) else onRate(r) },
                label = { Text(if (r >= 1e6) "%.1f MHz".format(r / 1e6) else "%.0f kHz".format(r / 1e3), fontSize = 12.sp) },
                colors = FilterChipDefaults.filterChipColors(selectedContainerColor = Accent.copy(alpha = 0.35f)),
            )
        }
        for (d in listOf(2, 4, 8)) {
            val span = st.rate / d
            val label = if (span >= 1e6) "%.1f MHz".format(span / 1e6) else "%.0f kHz".format(span / 1e3)
            FilterChip(
                selected = st.decimation == d, onClick = { onDecimation(d) },
                label = { Text(if (d == 1) label else "$label /$d", fontSize = 12.sp) },
                colors = FilterChipDefaults.filterChipColors(selectedContainerColor = Accent.copy(alpha = 0.35f)),
            )
        }
    }
}

@Composable
private fun ModeRow(st: Status, onMode: (String) -> Unit, modifier: Modifier) {
    Row(
        modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp, vertical = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        for (m in MODES) {
            FilterChip(
                selected = st.mode == m, onClick = { onMode(m) }, label = { Text(m) },
                colors = FilterChipDefaults.filterChipColors(selectedContainerColor = Accent.copy(alpha = 0.35f)),
            )
        }
    }
}
