package io.z2labs.sathunter.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.z2labs.sathunter.AprsState
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

private val Pkt = Color(0xFFFFC857)

/** The last APRS / AX.25 frames, newest at the bottom. */
@Composable
fun AprsPanel(
    a: AprsState, modifier: Modifier = Modifier, plugin: List<String> = emptyList(), pins: Int = 0, onMap: (() -> Unit)? = null, groundHz: Double? = null,
    title: String = "APRS", listening: String = "listening (NFM, AFSK 1200)...", extra: String? = null,
) {
    val fmt = SimpleDateFormat("HH:mm:ss", Locale.US)
    val tap = if (onMap != null) Modifier.clickable { onMap() } else Modifier
    Column(modifier.widthIn(max = 360.dp).background(Color(0xCC0A0F16), RoundedCornerShape(10.dp)).then(tap).padding(8.dp)) {
        if (groundHz != null) {
            Text("TERRESTRIAL APRS %.3f MHz · no tracking".format(groundHz / 1e6), color = SatYellow, fontSize = 11.sp, fontFamily = FontFamily.Monospace)
        }
        Text(
            "$title  ${a.count} frames" + (if (a.badCrc > 0) ", ${a.badCrc} bad CRC" else "") + (if (onMap != null) "   ⌖ $pins · map" else ""),
            color = Pkt, fontSize = 11.sp, fontFamily = FontFamily.Monospace,
        )
        if (a.frames.isEmpty()) {
            Text(listening, color = Dim, fontSize = 11.sp, fontFamily = FontFamily.Monospace)
        }
        if (extra != null) {
            Text(extra, color = Dim, fontSize = 11.sp, fontFamily = FontFamily.Monospace)
        }
        // Decoder plugins (iss-aprs, aprs-map) say what to show; without them the raw frames
        if (plugin.isNotEmpty()) {
            for (line in plugin.takeLast(5)) {
                Text(line, color = if (line.startsWith("⌖")) Pkt else Color(0xFFE8E3D5), fontSize = 11.sp, fontFamily = FontFamily.Monospace,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        } else for (f in a.frames.takeLast(4)) {
            Text(
                fmt.format(Date((f.time * 1000).toLong())) + " " + f.tnc2 + if (f.lat != null) "  ⌖" else "",
                color = Color(0xFFE8E3D5), fontSize = 11.sp, fontFamily = FontFamily.Monospace, maxLines = 2, overflow = TextOverflow.Ellipsis,
            )
        }
    }
}
