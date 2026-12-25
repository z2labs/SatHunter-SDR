package io.z2labs.sathunter.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.z2labs.sathunter.SatDetail
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin

/** Where a satellite is in its pass as a colour: green just after AOS, yellow around the
 *  maximum elevation, red close to LOS. */
fun passColor(frac: Double): Color {
    val f = frac.coerceIn(0.0, 1.0).toFloat()
    return if (f < 0.5f) lerp(Up, SatYellow, f * 2f) else lerp(SatYellow, Down, (f - 0.5f) * 2f)
}

/**
 * A tiny sky arc (horizon to horizon) with the satellite on it, coloured by [passColor]:
 * the pass progress of a satellite label on the spectrum. [topLeft] / [w] is its box, w x w/2.
 */
fun DrawScope.passGauge(topLeft: Offset, w: Float, frac: Double) {
    val r = w / 2f
    val c = Offset(topLeft.x + r, topLeft.y + r)
    drawArc(Color(0x99B4C0CC), 180f, 180f, false, Offset(topLeft.x, topLeft.y), Size(w, w), style = Stroke(1.dp.toPx()))
    val a = PI * (1.0 - frac.coerceIn(0.0, 1.0))
    val p = Offset(c.x + (r * cos(a)).toFloat(), c.y - (r * sin(a)).toFloat())
    drawCircle(Color(0xFF0A0F16), 3.2.dp.toPx(), p)
    drawCircle(passColor(frac), 2.4.dp.toPx(), p)
}

/**
 * One line for the selected satellite's pass: where "now" is between AOS and LOS.
 *   before AOS:  AOS in 4:12 · 21:23–21:34 · max 47°
 *   in the pass: AOS 21:23 ━━━●━━ LOS 21:34 · max 47° in 2:10
 *   after LOS:   pass over (LOS 21:34)
 */
@Composable
fun PassClock(d: SatDetail?, modifier: Modifier = Modifier) {
    val p = d?.pass ?: return
    val now = d.now
    val ts = 11.sp
    if (p.always) {
        Text(
            "${d.name.take(14)} · always above the horizon" + (d.el?.let { " · el %.0f°".format(it) } ?: ""),
            color = Dim, fontSize = ts, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = modifier,
        )
        return
    }
    val span = (p.los - p.aos).coerceAtLeast(1.0)
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        Text(d.name.take(12), color = Up, fontSize = ts, fontWeight = FontWeight.SemiBold, maxLines = 1)
        Spacer(Modifier.width(6.dp))
        when {
            now < p.aos -> Text(
                "AOS in ${fmtDuration(p.aos - now)} · ${fmtClock(p.aos)}–${fmtClock(p.los)} · max %.0f°".format(p.maxEl),
                color = SatYellow, fontSize = ts, maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            now > p.los -> Text("pass over (LOS ${fmtClock(p.los)})", color = Dim, fontSize = ts, maxLines = 1)
            else -> {
                val frac = ((now - p.aos) / span).coerceIn(0.0, 1.0)
                val fmax = ((p.tmax - p.aos) / span).coerceIn(0.0, 1.0)
                Text("AOS ${fmtClock(p.aos)}", color = Dim, fontSize = ts, maxLines = 1)
                Canvas(Modifier.padding(horizontal = 5.dp).width(64.dp).height(12.dp)) {
                    val y = size.height / 2f
                    val w = size.width
                    val sw = 2.5.dp.toPx()
                    drawLine(Color(0xFF243040), Offset(0f, y), Offset(w, y), sw)
                    // travelled part, in the colour of where the satellite is now
                    drawLine(passColor(frac).copy(alpha = 0.7f), Offset(0f, y), Offset((w * frac).toFloat(), y), sw)
                    // maximum elevation: a small tick
                    val xm = (w * fmax).toFloat()
                    drawLine(Color(0xFFB4C0CC), Offset(xm, y - 4.dp.toPx()), Offset(xm, y + 4.dp.toPx()), 1.dp.toPx())
                    val xn = (w * frac).toFloat()
                    drawCircle(Color(0xFF0A0F16), 5.dp.toPx(), Offset(xn, y))
                    drawCircle(passColor(frac), 4.dp.toPx(), Offset(xn, y))
                }
                val tail = if (now < p.tmax) {
                    "max %.0f° in %s".format(p.maxEl, fmtDuration(p.tmax - now))
                } else {
                    "max %.0f° passed · LOS in %s".format(p.maxEl, fmtDuration(p.los - now))
                }
                Text(
                    "LOS ${fmtClock(p.los)} · $tail", color = if (now < p.tmax) Color(0xFFE3EAF2) else passColor(frac),
                    fontSize = ts, maxLines = 1, overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}
