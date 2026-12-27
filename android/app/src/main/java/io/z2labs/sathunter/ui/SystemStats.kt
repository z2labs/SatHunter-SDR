package io.z2labs.sathunter.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.z2labs.sathunter.Engine
import io.z2labs.sathunter.Status
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

private val LineA = Color(0xFF3987E5)
private val LineB = Color(0xFFD95926)
private val Grid = Color(0xFF26313D)
private val Ink = Color(0xFFE3EAF2)

/** One line of a chart: the series' name in the engine's answer, its label, a factor for the unit */
private class Line(val key: String, val label: String, val scale: Double = 1.0)

/** [lo], [hi]: the axis covers at least this; [sum]: counts, shown as totals */
private class Chart(val title: String, val unit: String, val lines: List<Line>, val lo: Double?, val hi: Double?, val digits: Int = 0, val sum: Boolean = false)

private val charts = listOf(
    Chart("CPU, app (100 % = one core)", "%", listOf(Line("cpu_pct", "app")), 0.0, 100.0),
    Chart("Memory, app", "MB", listOf(Line("mem_mb", "app")), 0.0, 200.0),
    Chart("Battery temperature", "°C", listOf(Line("temp_c", "battery")), null, null, 1),
    Chart("Battery level", "%", listOf(Line("bat_pct", "battery")), 0.0, 100.0),
    Chart("Wi-Fi signal", "dBm", listOf(Line("rssi_dbm", "signal")), -80.0, -50.0),
    Chart("Wi-Fi link rate", "Mbit/s", listOf(Line("link_down_mbps", "down"), Line("link_up_mbps", "up")), 0.0, 50.0),
    Chart("Traffic of the app", "Mbit/s", listOf(Line("down_kbps", "down", 0.001), Line("up_kbps", "up", 0.001)), 0.0, 1.0, 2),
    Chart("Packets lost to the router", "%", listOf(Line("loss_pct", "lost")), 0.0, 20.0, 1),
    Chart("Answer time of the router", "ms", listOf(Line("ping_ms", "ping")), 0.0, 20.0, 1),
    Chart("Radio sample blocks lost", "", listOf(Line("dropped", "lost")), 0.0, 5.0, sum = true),
)

/** The phone and its Wi-Fi over the last hours and days (core: sysstats.rs) */
@Composable
fun SystemStatsScreen(st: Status, engine: Engine, onBack: () -> Unit) {
    BackHandler(onBack = onBack)
    var hours by rememberSaveable { mutableIntStateOf(6) }
    var data by remember { mutableStateOf<JSONObject?>(null) }
    var now by remember { mutableStateOf<JSONObject?>(null) }
    // the moment touched in one chart is marked in all
    var mark by remember(hours) { mutableStateOf<Int?>(null) }
    LaunchedEffect(hours) {
        while (true) {
            withContext(Dispatchers.Default) {
                val d = engine.cmd("sys_stats", JSONObject().put("hours", hours).put("points", 240))
                val s = engine.cmd("status")
                if (d.optBoolean("ok")) data = d
                if (s.optBoolean("ok")) now = s
            }
            delay(10_000)
        }
    }
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 8.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            TextButton(onClick = onBack) { Text("‹ Settings") }
            Text("System statistics", fontWeight = FontWeight.Bold, fontSize = 18.sp, color = Accent)
        }
        NowRows(st, now)
        Row(horizontalArrangement = Arrangement.spacedBy(6.dp), modifier = Modifier.padding(top = 6.dp)) {
            for ((h, name) in listOf(1 to "1 h", 6 to "6 h", 24 to "24 h", 168 to "7 days")) FilterChip(selected = hours == h, onClick = { hours = h }, label = { Text(name) })
        }
        val d = data
        if (d == null) {
            Text("Reading...", color = Dim, fontSize = 12.sp)
            return@Column
        }
        Issues(d, hours)
        Text("Touch a chart for the values at that moment.", color = Dim, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
        // side by side when the phone lies on its side
        BoxWithConstraints(Modifier.fillMaxWidth()) {
            val cols = if (maxWidth > 560.dp) 2 else 1
            Column {
                for (row in charts.chunked(cols)) Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    for (c in row) Box(Modifier.weight(1f)) { LineChart(c, d, hours, mark) { mark = it } }
                    if (row.size < cols) Box(Modifier.weight(1f))
                }
            }
        }
        Text("One value a minute, kept for 7 days on this phone only. The link rate is what the radio agreed with the access point; the traffic is what the app really sent and received.",
            color = Dim, fontSize = 12.sp, modifier = Modifier.padding(vertical = 10.dp))
    }
}

private fun f(s: String, vararg a: Any) = s.format(Locale.ROOT, *a)

private fun JSONObject.num(k: String): Double? = if (isNull(k)) null else optDouble(k).takeIf { it.isFinite() }

@Composable
private fun NowRows(st: Status, s: JSONObject?) {
    val l = st.load
    val b = s?.optJSONObject("battery")
    val dev = s?.optJSONObject("device")
    val n = dev?.optJSONObject("net")
    @Composable
    fun row(name: String, v: String) = Row {
        Text(name, color = Dim, fontSize = 13.sp, modifier = Modifier.width(76.dp))
        Text(v, fontSize = 13.sp, color = Ink)
    }
    if (l != null) {
        row("CPU", f("%.0f %% of %d %%, receiver %.0f %%", l.cpu, l.cores * 100, l.dsp))
        l.mem?.let { m -> row("Memory", f("%.0f MB", m) + (l.memFree?.let { f(", %.1f GB free on the phone", it / 1024) } ?: "")) }
    }
    dev?.num("storage_free_mb")?.let { row("Storage", f("%.1f GB free", it / 1024)) }
    if (b != null) row("Battery", f("%.0f %%, %.2f V, %.0f °C", b.optDouble("pct"), b.optDouble("volts"), b.optDouble("temp_c")) + if (b.optBoolean("charging")) ", charging" else "")
    if (n != null) row("Wi-Fi", if (!n.optBoolean("wifi")) "not connected" else listOfNotNull(
        n.num("rssi_dbm")?.let { f("%.0f dBm", it) },
        n.num("channel")?.let { f("channel %.0f", it) },
        n.num("link_down_mbps")?.let { f("link %.0f Mbit/s down", it) },
        n.num("link_up_mbps")?.let { f("%.0f Mbit/s up", it) },
        n.num("loss_pct")?.let { f("%.0f %% lost", it) },
    ).joinToString(", "))
}

@Composable
private fun Issues(d: JSONObject, hours: Int) {
    val a = d.optJSONArray("events") ?: return
    var all by remember { mutableStateOf(false) }
    Text("Issues and changes", fontWeight = FontWeight.Bold, fontSize = 14.sp, modifier = Modifier.padding(top = 10.dp, bottom = 2.dp))
    if (a.length() == 0) Text("None.", color = Dim, fontSize = 13.sp)
    val time = remember(hours) { SimpleDateFormat(if (hours > 24) "MM-dd HH:mm" else "HH:mm", Locale.ROOT) }
    val shown = if (all) a.length() else minOf(a.length(), 6)
    for (k in 0 until shown) {
        val e = a.getJSONObject(k)
        val t = e.optDouble("t")
        val end = e.num("end")
        val warn = e.optBoolean("warn")
        val span = when {
            end == null -> "now, since " + time.format(Date((t * 1000).toLong()))
            end - t < 1 -> time.format(Date((t * 1000).toLong()))
            else -> time.format(Date((t * 1000).toLong())) + ", " + if (end - t < 90) f("%.0f s", end - t) else if (end - t < 5400) f("%.0f min", (end - t) / 60) else f("%.1f h", (end - t) / 3600)
        }
        Row(Modifier.padding(vertical = 1.dp)) {
            Text(if (warn) "! " else "· ", color = if (!warn) Dim else if (end == null) Down else SatYellow, fontWeight = FontWeight.Bold, fontSize = 13.sp)
            Text(e.optString("text"), Modifier.weight(1f), fontSize = 13.sp)
            Text(span, color = Dim, fontSize = 12.sp, modifier = Modifier.padding(start = 8.dp))
        }
    }
    if (a.length() > 6) TextButton(onClick = { all = !all }) { Text(if (all) "Show less" else "Show all ${a.length()}") }
}

@Composable
private fun LineChart(c: Chart, d: JSONObject, hours: Int, mark: Int?, onMark: (Int?) -> Unit) {
    val n = d.optInt("n")
    val series = d.optJSONObject("series") ?: return
    if (n < 2) return
    val rows = remember(d) {
        c.lines.map { l -> val a = series.optJSONArray(l.key); DoubleArray(n) { k -> if (a == null || a.isNull(k)) Double.NaN else a.optDouble(k) * l.scale } }
    }
    val known = rows.flatMap { r -> r.filter { it.isFinite() } }
    val fmt = { v: Double -> f("%.${c.digits}f", v) }
    val unit = if (c.unit.isEmpty()) "" else " " + c.unit
    val time = remember(hours) { SimpleDateFormat(if (hours > 24) "MM-dd HH:mm" else "HH:mm", Locale.ROOT) }
    val at = { k: Int -> time.format(Date(((d.optDouble("t0") + k * d.optDouble("step_s")) * 1000).toLong())) }
    Column(Modifier.fillMaxWidth().padding(top = 12.dp)) {
        Text(c.title, fontSize = 13.sp, fontWeight = FontWeight.Medium, color = Ink)
        if (known.isEmpty()) {
            Text("No values yet.", color = Dim, fontSize = 12.sp)
            return@Column
        }
        // The values: of the moment touched, else a summary
        Row(verticalAlignment = Alignment.CenterVertically) {
            for ((k, l) in c.lines.withIndex()) {
                val v = rows[k].filter { it.isFinite() }
                if (c.lines.size > 1) Box(Modifier.padding(end = 4.dp).size(10.dp, 3.dp).background(if (k == 0) LineA else LineB, RoundedCornerShape(2.dp)))
                val name = if (c.lines.size > 1) l.label + " " else ""
                Text(
                    name + when {
                        mark != null -> rows[k].getOrNull(mark)?.takeIf { it.isFinite() }?.let { fmt(it) + unit } ?: "-"
                        v.isEmpty() -> "-"
                        c.sum -> "total " + fmt(v.sum())
                        else -> fmt(v.average()) + " (" + fmt(v.min()) + " to " + fmt(v.max()) + ")" + unit
                    },
                    color = Dim, fontSize = 12.sp, modifier = Modifier.padding(end = 10.dp),
                )
            }
            if (mark != null) Text(at(mark), color = Dim, fontSize = 12.sp)
        }
        var lo = minOf(c.lo ?: known.min(), known.min())
        var hi = maxOf(c.hi ?: known.max(), known.max())
        if (hi - lo < 4 && c.lo == null) { val m = (hi + lo) / 2; lo = m - 2; hi = m + 2 }
        Row(Modifier.fillMaxWidth().height(84.dp).padding(top = 2.dp)) {
            Column(Modifier.width(38.dp).height(84.dp), verticalArrangement = Arrangement.SpaceBetween) {
                Text(fmt(hi), color = Dim, fontSize = 10.sp, lineHeight = 11.sp)
                Text(fmt(lo), color = Dim, fontSize = 10.sp, lineHeight = 11.sp)
            }
            Canvas(
                Modifier.weight(1f).height(84.dp)
                    .pointerInput(n) { detectTapGestures { onMark((it.x / size.width * (n - 1) + 0.5f).toInt().coerceIn(0, n - 1)) } }
                    .pointerInput(n) { detectHorizontalDragGestures { p, _ -> p.consume(); onMark((p.position.x / size.width * (n - 1) + 0.5f).toInt().coerceIn(0, n - 1)) } },
            ) {
                val w = 2.dp.toPx()
                val y = { v: Double -> (size.height - w) * (1 - ((v - lo) / (hi - lo)).toFloat()) + w / 2 }
                val x = { k: Int -> size.width * k / (n - 1) }
                for (g in 0..2) drawLine(Grid, Offset(0f, (size.height - 1) * g / 2), Offset(size.width, (size.height - 1) * g / 2), 1f)
                mark?.let { drawLine(Dim, Offset(x(it), 0f), Offset(x(it), size.height), 1f) }
                for ((k, r) in rows.withIndex()) {
                    val col = if (k == 0) LineA else LineB
                    val p = Path()
                    var on = false
                    for (j in 0 until n) {
                        if (!r[j].isFinite()) { on = false; continue }
                        if (on) p.lineTo(x(j), y(r[j])) else p.moveTo(x(j), y(r[j]))
                        // a single value between two pauses is a dot
                        if (!on && (j + 1 >= n || !r[j + 1].isFinite())) drawCircle(col, w, Offset(x(j), y(r[j])))
                        on = true
                    }
                    drawPath(p, col, style = Stroke(w, cap = StrokeCap.Round, join = StrokeJoin.Round))
                    mark?.let { m -> r.getOrNull(m)?.takeIf { it.isFinite() }?.let { drawCircle(Bg, 2.5f * w, Offset(x(m), y(it))); drawCircle(col, 1.8f * w, Offset(x(m), y(it))) } }
                }
            }
        }
        Row(Modifier.fillMaxWidth().padding(start = 38.dp), horizontalArrangement = Arrangement.SpaceBetween) {
            for (k in listOf(0, n / 2, n - 1)) Text(at(k), color = Dim, fontSize = 10.sp)
        }
    }
}
