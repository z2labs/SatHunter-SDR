package io.z2labs.sathunter.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.ui.graphics.Color
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.TextButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.z2labs.sathunter.BuildConfig
import io.z2labs.sathunter.Engine
import io.z2labs.sathunter.Status
import io.z2labs.sathunter.Updater
import io.z2labs.sathunter.rateLabel
import androidx.compose.runtime.collectAsState

@Composable
private fun Section(title: String) {
    Text(title, fontWeight = FontWeight.Bold, fontSize = 16.sp, color = Accent, modifier = Modifier.padding(top = 14.dp, bottom = 4.dp))
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun SettingsScreen(
    st: Status,
    engine: Engine,
    updater: Updater,
    compassOn: Boolean,
    onCompass: (Boolean) -> Unit,
    gpsInfo: String,
    onFollowGps: (Boolean) -> Unit,
    guardMin: Int = 2,
    onGuard: (Int) -> Unit = {},
) {
    // a page of its own, in this window: the lab link's screenshots show it too
    var stats by androidx.compose.runtime.saveable.rememberSaveable { mutableStateOf(false) }
    val scroll = rememberScrollState()
    if (stats) {
        SystemStatsScreen(st, engine) { stats = false }
        return
    }
    Column(Modifier.fillMaxSize().verticalScroll(scroll).padding(horizontal = 16.dp, vertical = 8.dp)) {
        Section("Receiver")
        Text("Source", fontSize = 14.sp)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            for ((id, name) in listOf("demo" to "Demo", "rtl" to "RTL-SDR", "esp" to "ESP-SDR (ESP32)", "s31" to "ESP32-S31 stream", "hackrf" to "HackRF One")) {
                FilterChip(
                    selected = st.source == id, onClick = { engine.source(id) }, enabled = id == "demo" || id in st.devices,
                    label = { Text(name) },
                )
            }
        }
        Text(
            if (st.sourceStatus.isNotEmpty()) st.sourceStatus else "Plug in an RTL-SDR, an ESP32 with ESP-SDR firmware (its native USB port) an ESP32-S31 with the stream firmware (its high-speed USB port) or a HackRF One with an OTG cable. The S3 and the S31 are full receivers; the C5, C6 and other ESP32s show the spectrum and waterfall only.",
            color = Dim, fontSize = 12.sp,
        )
        if ("esp" in st.devices && (st.esp.chip.isNotEmpty() || st.esp.flashStage.isNotEmpty() || st.esp.offer == "install")) EspFirmwareRow(st.esp) { engine.espFlash() }
        Text("Sample rate", fontSize = 14.sp, modifier = Modifier.padding(top = 8.dp))
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            for (r in st.rates.ifEmpty { listOf(2_400_000.0, 2_048_000.0, 1_024_000.0, 250_000.0) }) {
                FilterChip(selected = st.rate == r, onClick = { engine.rate(r) }, label = { Text(if (r >= 1e6) "%.3f MS/s".format(r / 1e6) else "%.1f kS/s".format(r / 1e3)) })
            }
        }
        if (st.source != "esp") {
            // Like SDR++'s decimation: a narrower span with finer FFT bins and less CPU
            Text("Decimation", fontSize = 14.sp, modifier = Modifier.padding(top = 8.dp))
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (d in listOf(1, 2, 4, 8)) {
                    val span = st.rate / d
                    val label = if (d == 1) "Off" else "/$d · " + if (span >= 1e6) "%.1f MHz".format(span / 1e6) else "%.0f kHz".format(span / 1e3)
                    FilterChip(selected = st.decimation == d, onClick = { engine.decimation(d) }, label = { Text(label) })
                }
            }
            Text("Narrows the spectrum around the VFO: weak beacons stand out more, the phone works less.", color = Dim, fontSize = 12.sp)
        }
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
            Column(Modifier.weight(1f)) {
                Text("Center tuning", fontSize = 14.sp)
                Text("The VFO stays in the middle, tuning moves the whole spectrum", color = Dim, fontSize = 12.sp)
            }
            Switch(checked = st.centerTuning, onCheckedChange = { engine.centerTuning(it) })
        }
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
            Text("Automatic gain", Modifier.weight(1f), fontSize = 14.sp)
            Switch(checked = st.gain == null, onCheckedChange = { engine.gain(if (it) null else if (st.source == "esp" || st.source == "s31") (st.gains.maxOrNull() ?: 60.0).coerceAtMost(60.0) else 32.8) })
        }
        if (st.gain != null) {
            var g by remember(st.gain) { mutableFloatStateOf(st.gain.toFloat()) }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(if (st.source == "esp" || st.source == "s31") "index %.0f".format(g) else "%.1f dB".format(g), Modifier.width(70.dp), fontSize = 14.sp)
                val gmax = (st.gains.maxOrNull() ?: 49.6).toFloat().coerceAtLeast(1f)
                Slider(value = g.coerceIn(0f, gmax), onValueChange = { g = it }, valueRange = 0f..gmax, onValueChangeFinished = { engine.gain(g.toDouble()) })
            }
        }
        if (st.hasBiasTee) {
            Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
                Column(Modifier.weight(1f)) {
                    Text("Bias tee (4.5 V to the antenna)", fontSize = 14.sp)
                    Text(
                        "Powers an LNA or active antenna through the coax. Only switch it on when one is connected: a DC-shorted antenna or a device without a DC block can be damaged.",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.biasTee, onCheckedChange = { engine.biasTee(it) })
            }
            // Crystal correction: an RTL-SDR is often 1-2 ppm off, ~0.5-1 kHz at 435 MHz,
            // enough to put a CW beacon outside its filter
            var ppmText by remember(st.ppm) { mutableStateOf("%.1f".format(st.ppm)) }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
                OutlinedTextField(ppmText, { ppmText = it }, label = { Text("Frequency correction (ppm)") }, singleLine = true, modifier = Modifier.weight(1f),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal))
                Button(onClick = { ppmText.replace(',', '.').toDoubleOrNull()?.let { engine.ppm(it) } }) { Text("Set") }
            }
            Text("Tune to a known signal; if it shows X Hz too high at F MHz, enter X / F (e.g. +600 Hz at 435 MHz = 1.4).", color = Dim, fontSize = 12.sp)
        }
        Text("FFT size", fontSize = 14.sp, modifier = Modifier.padding(top = 8.dp))
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            for (n in listOf(2048, 4096, 8192, 16384)) {
                FilterChip(selected = st.bins == n, onClick = { engine.fft(n) }, label = { Text("$n") })
            }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Ground station")
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Follow the phone's GPS", Modifier.weight(1f), fontSize = 14.sp)
            Switch(checked = st.followGps, onCheckedChange = onFollowGps)
        }
        if (st.followGps && gpsInfo.isNotEmpty()) Text(gpsInfo, color = Dim, fontSize = 12.sp)
        var lat by remember(st.lat) { mutableStateOf("%.5f".format(st.lat)) }
        var lon by remember(st.lon) { mutableStateOf("%.5f".format(st.lon)) }
        var alt by remember(st.altM) { mutableStateOf("%.0f".format(st.altM)) }
        var loc by remember(st.locator) { mutableStateOf(st.locator) }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(lat, { lat = it }, label = { Text("Latitude") }, singleLine = true, modifier = Modifier.weight(1f),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal))
            OutlinedTextField(lon, { lon = it }, label = { Text("Longitude") }, singleLine = true, modifier = Modifier.weight(1f),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal))
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(alt, { alt = it }, label = { Text("Altitude m") }, singleLine = true, modifier = Modifier.weight(1f),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
            Button(onClick = {
                val la = lat.replace(',', '.').toDoubleOrNull()
                val lo = lon.replace(',', '.').toDoubleOrNull()
                if (la != null && lo != null) engine.station(la, lo, alt.toDoubleOrNull())
            }) { Text("Set") }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            OutlinedTextField(loc, { loc = it }, label = { Text("Maidenhead locator") }, singleLine = true, modifier = Modifier.weight(1f))
            Button(onClick = { engine.locator(loc) }) { Text("Set") }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Decoders")
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Automatic", fontSize = 14.sp)
                Text("The selected satellite sets the mode and the decoder.", color = Dim, fontSize = 12.sp)
                Text("Now: " + activeDecoders(st).ifEmpty { "none" }, fontSize = 12.sp)
            }
            Switch(checked = st.autoDemod, onCheckedChange = { engine.autoDemod(it) })
        }
        var manual by androidx.compose.runtime.saveable.rememberSaveable { mutableStateOf(false) }
        TextButton(onClick = { manual = !manual }) { Text((if (manual) "▾ " else "▸ ") + "Manual settings") }
        if (manual) {
            Text("Only needed when a satellite sends something else than SatNOGS lists. Selecting a satellite sets them again while Automatic is on.",
                color = Dim, fontSize = 12.sp)
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("APRS / packet (AFSK 1200, AX.25)", fontSize = 14.sp)
                    Text("ISS digipeater on 145.825 MHz and APRS CubeSats, in NFM. The frames show in a panel on the receiver screen.", color = Dim, fontSize = 12.sp)
                }
                Switch(checked = st.aprs.on, onCheckedChange = { engine.aprs(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Decoder plugins", fontSize = 14.sp)
                    Text("Small Luau scripts turn the decoded frames into readable lines and map positions (ISS APRS, generic APRS).", color = Dim, fontSize = 12.sp)
                }
                Switch(checked = st.pluginsOn, onCheckedChange = { engine.plugins(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("SSTV pictures (Robot 36, PD120)", fontSize = 14.sp)
                    Text("ISS SSTV events on 145.800 MHz, in NFM. The picture builds up in a panel on the receiver screen.", color = Dim, fontSize = 12.sp)
                }
                Switch(checked = st.sstv.on, onCheckedChange = { engine.sstv(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("${st.fsk.baud.toInt()} bd FSK (G3RUH)", fontSize = 14.sp)
                    Text(
                        "Telemetry of most FSK / GMSK cubesats (AX.25 and other HDLC frames). With auto demod the bit rate comes from the satellite's SatNOGS downlink. NFM is widened to fit when switched on. " +
                            if (st.fsk.on) "${st.fsk.count} frames" else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.fsk.on, onCheckedChange = { engine.fsk9k6(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("LoRa ${st.lora.label} (CR 4/${st.lora.cr + 4})", fontSize = 14.sp)
                    Text(
                        "LoRa cubesats: NORBY, NORBY-2, MULE-4T, TRISAT (SF10, 250 kHz, sync word 0x12). Its own channel around the VFO, " +
                            "independent of the audio mode. With auto demod the settings come from the satellite's SatNOGS downlink. " +
                            "Needs an RTL-SDR or a HackRF (the ESP boards' rate is too low). " +
                            if (st.lora.on) (if (st.lora.rateOk) "${st.lora.count} frames, ${st.lora.badCrc} bad CRC" else "Sample rate too low.") else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.lora.on, onCheckedChange = { engine.lora(it) })
            }
            if (st.lora.on) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for (sf in 7..12) {
                        FilterChip(selected = st.lora.sf == sf, onClick = { engine.lora(true, sf = sf) }, label = { Text("SF$sf") })
                    }
                }
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for ((bw, name) in listOf(62_500.0 to "62.5 kHz", 125_000.0 to "125 kHz", 250_000.0 to "250 kHz", 500_000.0 to "500 kHz")) {
                        FilterChip(selected = kotlin.math.abs(st.lora.bw - bw) < 1.0, onClick = { engine.lora(true, bw = bw) }, label = { Text(name) })
                    }
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("HUNITY / SMOG (BME, RA FEC)", fontSize = 14.sp)
                    Text(
                        "The Hungarian BME PocketQubes: HUNITY (437.390 MHz), MRC-100, SMOG-1, SMOG-P, ATL-1. All four bit rates (1k25, 2k5, 5k, 12k5) at once, " +
                            "as the satellite switches between them. Auto demod picks it for these satellites; NFM is widened to 31 kHz. " +
                            if (st.smog.on) "${st.smog.count} frames" + (if (st.smog.rate > 0) ", last at ${rateLabel(st.smog.rate)}" else "") else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.smog.on, onCheckedChange = { engine.smog(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("${st.bpsk.label} (${st.bpsk.framingName})", fontSize = 14.sp)
                    Text(
                        "Costas loop and clock recovery on the channel IQ. AX.25 G3RUH: CRIMSON-1 (2k4) and most amateur BPSK; " +
                            "CCSDS concatenated (Viterbi + Reed-Solomon): ASRTU-1 (9k6). Auto demod picks it with the satellite's rate and framing. " +
                            if (st.bpsk.on) "${st.bpsk.count} frames, ${st.bpsk.bad} failed" else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.bpsk.on, onCheckedChange = { engine.bpsk(it) })
            }
            if (st.bpsk.on) {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for ((b, name) in listOf(1200.0 to "1k2", 2400.0 to "2k4", 4800.0 to "4k8", 9600.0 to "9k6")) {
                        FilterChip(selected = kotlin.math.abs(st.bpsk.baud - b) < 1.0, onClick = { engine.bpsk(true, baud = b) }, label = { Text(name) })
                    }
                }
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for ((f, name) in listOf("G3RUH" to "AX.25 G3RUH", "CCSDS-DIFF" to "CCSDS diff.", "CCSDS" to "CCSDS")) {
                        FilterChip(selected = st.bpsk.framing == f, onClick = { engine.bpsk(true, framing = f) }, label = { Text(name) })
                    }
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("${st.ax100.label} (ASM + Golay, Reed-Solomon)", fontSize = 14.sp)
                    Text(
                        "GomSpace AX100 bursts: FORESAIL-1p (Skylink, 9k6 GMSK). Each burst is found within +-5 kHz of the VFO, centred and filtered " +
                            "on its own, so a few kHz of Doppler error do not matter. Auto demod picks it for FORESAIL-1p. " +
                            if (st.ax100.on) "${st.ax100.bursts} bursts, ${st.ax100.count} frames" else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.ax100.on, onCheckedChange = { engine.ax100(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("${st.geoscan.label} (Geoscan bursts)", fontSize = 14.sp)
                    Text(
                        "9k6: the CC1125 framing of Geoscan-built cubesats (GEOSCAN-EDELVEIS, Geoscan-1 .. -6, TUSUR-GO, VIZARD-ION ...: sync word, PN9, CRC). " +
                            "38k4: Hors 1's fast downlink (convolutional code, ASM, CRC). Bursts are searched around the VFO; auto demod picks it for these satellites. " +
                            if (st.geoscan.on) "${st.geoscan.bursts} bursts, ${st.geoscan.count} frames" else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.geoscan.on, onCheckedChange = { engine.geoscan(it) })
            }
            if (st.geoscan.on) {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for ((b, name) in listOf(9600.0 to "9k6 Geoscan", 38400.0 to "38k4 Hors 1")) {
                        FilterChip(selected = kotlin.math.abs(st.geoscan.baud - b) < 1.0, onClick = { engine.geoscan(true, baud = b) }, label = { Text(name) })
                    }
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Whole band", fontSize = 14.sp)
                    Text(
                        "Also decodes other satellites in the receiver's whole span while you listen to one (9k6 FSK, AX100, Geoscan, USP, BPSK). " +
                            "Needs up to one more CPU core. These frames are not sent to SatNOGS. Works best without decimation. " +
                            if (st.wholeBand.on) "${st.wholeBand.count} frames, %.0f %% of a core".format(st.wholeBand.loadPct) else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.wholeBand.on, onCheckedChange = { engine.wholeBand(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("USP (SPUTNIX / Geoscan GMSK)", fontSize = 14.sp)
                    Text(
                        "Telemetry of ~30 Russian cubesats (UmKA-1, CubeSX-HSE, VIZARD, Monitor ...): Viterbi + Reed-Solomon, AX.25 inside. All four bit rates " +
                            "(1k2, 2k4, 4k8, 9k6) at once. Auto demod picks it when SatNOGS says USP; NFM is widened to 25 kHz. " +
                            if (st.usp.on) "${st.usp.count} frames" + (if (st.usp.rate > 0) ", last at ${rateLabel(st.usp.rate)}" else "") else "",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.usp.on, onCheckedChange = { engine.usp(it) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Terrestrial APRS mode", fontSize = 14.sp, color = if (st.groundAprs) SatYellow else Color.Unspecified)
                    Text(
                        "For testing: the local APRS network on a fixed frequency, Doppler tracking off, all stations on the map. " +
                            "Tracking a satellite again ends it.",
                        color = Dim, fontSize = 12.sp,
                    )
                }
                Switch(checked = st.groundAprs, onCheckedChange = { engine.groundAprs(it) })
            }
            if (st.groundAprs) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for ((hz, name) in listOf(144.800e6 to "144.800 Europe", 144.390e6 to "144.390 N. America", 145.175e6 to "145.175 Australia", 144.640e6 to "144.640 China", 145.825e6 to "145.825 ISS / sats")) {
                        FilterChip(selected = kotlin.math.abs(st.groundAprsHz - hz) < 1.0, onClick = { engine.groundAprs(true, hz) }, label = { Text(name) })
                    }
                }
            }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Share with SatNOGS")
        SatnogsRows(st.satnogs, engine)

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Interference")
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text("Noise blanker", fontSize = 14.sp)
                Text(
                    "Zeroes short impulses (sparks, switching transients) that jump well above the average level, before the channel filter. " +
                        "Packets, chirps and key-downs are longer than an impulse and are left alone. Broadband noise that just raises the floor cannot be blanked. " +
                        if (st.rfi.nb && st.running) "%.3f %% of the samples blanked".format(st.rfi.blankedPct) else "",
                    color = Dim, fontSize = 12.sp,
                )
            }
            Switch(checked = st.rfi.nb, onCheckedChange = { engine.rfi(nb = it) })
        }
        if (st.rfi.nb) {
            var thr by remember(st.rfi.nbThresholdDb) { mutableFloatStateOf(st.rfi.nbThresholdDb.toFloat()) }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("%.0f dB".format(thr), Modifier.width(70.dp), fontSize = 14.sp)
                Slider(value = thr, onValueChange = { thr = it }, valueRange = 6f..24f, steps = 17, onValueChangeFinished = { engine.rfi(nbThresholdDb = thr.toDouble()) })
            }
            Text("Threshold over the average power. Lower blanks more (below about 10 dB it starts to cut the noise itself and costs frames).", color = Dim, fontSize = 12.sp)
        }
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 8.dp)) {
            Column(Modifier.weight(1f)) {
                Text("Automatic notches (terrestrial carriers)", fontSize = 14.sp)
                Text(
                    "A narrow strong carrier that stays on one frequency for seconds while the satellite drifts with Doppler is a local transmitter: " +
                        "it gets a 250 Hz notch when it is in or near the channel (4 at most). The satellite's own frequency is never notched. " +
                        "Long press on the waterfall for a manual notch there (again to remove it); a long press on the spectrum reads out the level.",
                    color = Dim, fontSize = 12.sp,
                )
            }
            Switch(checked = st.rfi.autoNotch, onCheckedChange = { engine.rfi(autoNotch = it) })
        }
        if (st.rfi.notches.isNotEmpty() || st.rfi.manual.isNotEmpty()) {
            val active = st.rfi.notches.joinToString(", ") { "%.4f".format(it.hz / 1e6) + if (it.manual) " (manual)" else " (%.0f dB)".format(it.db) }
            Text(if (active.isNotEmpty()) "Notches: $active MHz" else "Manual notches: " + st.rfi.manual.joinToString(", ") { "%.4f".format(it / 1e6) } + " MHz",
                color = SatYellow, fontSize = 12.sp)
            if (st.rfi.manual.isNotEmpty()) TextButton(onClick = { engine.notchClear() }) { Text("Remove the manual notches") }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Screen")
        Text("Screen saver (protects an AMOLED screen during long passes and measurements)", fontSize = 14.sp)
        Text("After this long without a touch the screen goes black and dim; a small summary (frequency, satellite, signal, lab phase, last decode, battery) moves around so no pixel stays lit. The receiver keeps running; tap to wake.",
            color = Dim, fontSize = 12.sp)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            for ((m, label) in listOf(0 to "Off", 1 to "1 min", 2 to "2 min", 5 to "5 min", 10 to "10 min")) {
                FilterChip(selected = guardMin == m, onClick = { onGuard(m) }, label = { Text(label) })
            }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Lab testing")
        val labCtx = androidx.compose.ui.platform.LocalContext.current
        // Off by default: nothing listens on the network until this box is ticked
        Row(verticalAlignment = Alignment.CenterVertically) {
            androidx.compose.material3.Checkbox(checked = st.debugMode, onCheckedChange = { on ->
                // Play build: the first time it is switched on, the PIN becomes random (the GitHub
                // build keeps the lab's fixed default)
                val prefs = labCtx.getSharedPreferences("ui", android.content.Context.MODE_PRIVATE)
                if (on && !BuildConfig.SELF_UPDATE && st.labPin == "1027" && !prefs.getBoolean("play_pin_reset", false)) {
                    prefs.edit().putBoolean("play_pin_reset", true).apply()
                    engine.labPin("")
                }
                engine.debugMode(on)
            })
            Column(Modifier.weight(1f)) {
                Text("Lab testing mode", fontSize = 14.sp)
                Text(
                    "For measurements only. Opens a PIN-protected link on the local network: a PC on the same Wi-Fi or USB Ethernet drives a signal generator and reads the receiver (tools/lab/lab.py). The lab console on the receiver screen shows the address and the PIN. Off: nothing listens on the network.",
                    color = Dim, fontSize = 12.sp,
                )
            }
        }
        if (st.debugMode) {
            var pin by remember(st.labPin) { mutableStateOf(st.labPin) }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                OutlinedTextField(pin, { pin = it.filter(Char::isDigit).take(8) }, label = { Text("Lab PIN (4-8 digits, empty = random)") }, singleLine = true,
                    modifier = Modifier.weight(1f), keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword))
                Button(onClick = { engine.labPin(pin) }) { Text("Set") }
            }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Radar")
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Compass (turn the radar with the phone, aim at the satellite)", Modifier.weight(1f), fontSize = 14.sp)
            Switch(checked = compassOn, onCheckedChange = onCompass)
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Updates")
        if (!BuildConfig.SELF_UPDATE) {
            Text("Updates come through Google Play.", color = Dim, fontSize = 12.sp)
        } else {
            val upd by updater.state.collectAsState()
            var pre by remember { mutableStateOf(updater.includePrerelease) }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Beta and lab builds too", Modifier.weight(1f), fontSize = 14.sp)
                Switch(checked = pre, onCheckedChange = { pre = it; updater.includePrerelease = it })
            }
            Text(updateText(upd), color = Dim, fontSize = 12.sp)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = { updater.check(pre) }) { Text("Check now") }
                (upd as? Updater.State.Available)?.let { a -> Button(onClick = { updater.install(a.rel) }) { Text("Install ${a.rel.tag}") } }
                if (upd is Updater.State.Ready) Button(onClick = { updater.openHeld() }) { Text("Install") }
            }
            // Unattended (lab) updates: Android 12+ installs updates of this app without the dialog;
            // reopening it afterwards needs "Display over other apps"
            val ctx = androidx.compose.ui.platform.LocalContext.current
            val overlay = android.provider.Settings.canDrawOverlays(ctx)
            Text(
                if (!updater.silentWorks) "Updates need a tap on Install on this phone (it refuses installs without confirmation)."
                else if (overlay) "Unattended updates: the app reopens itself after an update." else "Unattended updates: allow \"Display over other apps\" so the app reopens itself after an update (lab runs overnight).",
                color = Dim, fontSize = 12.sp,
            )
            if (!overlay) Button(onClick = {
                ctx.startActivity(android.content.Intent(android.provider.Settings.ACTION_MANAGE_OVERLAY_PERMISSION, android.net.Uri.parse("package:${ctx.packageName}"))
                    .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK))
            }) { Text("Allow reopening") }
        }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("Phone load")
        LoadText(st)
        Button(onClick = { stats = true }, modifier = Modifier.padding(top = 4.dp)) { Text("System statistics") }

        HorizontalDivider(Modifier.padding(top = 12.dp))
        Section("About")
        Text("SatHunterSDR ${BuildConfig.VERSION_NAME} (${BuildConfig.GIT_REV})", fontSize = 14.sp)
        Text("Z2Labs · GPL-3.0-or-later · github.com/z2labs/SatHunter-SDR", color = Dim, fontSize = 12.sp)
        Text("Satellite data: SatNOGS DB (CC BY-SA 4.0), CelesTrak.", color = Dim, fontSize = 12.sp)
        var licences by remember { mutableStateOf(false) }
        Button(onClick = { licences = true }) { Text("Open-source licences") }
        if (licences) LicencesDialog { licences = false }
    }
}

/** What runs now, in words */
private fun activeDecoders(st: Status): String = listOfNotNull(
    "APRS / packet 1k2".takeIf { st.aprs.on },
    "SSTV".takeIf { st.sstv.on },
    "${st.fsk.baud.toInt()} bd FSK (G3RUH)".takeIf { st.fsk.on },
    "LoRa ${st.lora.label}".takeIf { st.lora.on },
    "HUNITY / SMOG".takeIf { st.smog.on },
    st.bpsk.label.takeIf { st.bpsk.on },
    "${st.ax100.label} (AX100)".takeIf { st.ax100.on },
    "${st.geoscan.label} (Geoscan bursts)".takeIf { st.geoscan.on },
    "USP".takeIf { st.usp.on },
    st.special.label.takeIf { st.special.on },
).joinToString(", ")

/** Decoded frames to SatNOGS DB: off until the user gives a name and switches it on */
@Composable
private fun SatnogsRows(s: io.z2labs.sathunter.SatnogsState, engine: Engine) {
    var name by remember(s.source) { mutableStateOf(s.source) }
    var skip by remember(s.skip) { mutableStateOf(s.skip.joinToString(", ")) }
    val ids = { skip.split(',', ' ', ';').mapNotNull { it.trim().toLongOrNull() } }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text("Send decoded frames to SatNOGS DB", fontSize = 14.sp)
            Text("Your frames help the satellite's team and everyone who follows it. Public: the frame, the time, the name below and the middle of your " +
                "locator square (about 150 x 110 km), never your exact place. Frames wait on the phone while there is no internet.", color = Dim, fontSize = 12.sp)
        }
        Switch(checked = s.on, enabled = s.on || name.isNotBlank(), onCheckedChange = { engine.satnogs(it, name, ids()) })
    }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        OutlinedTextField(name, { name = it }, label = { Text("Callsign or station name") }, singleLine = true, modifier = Modifier.weight(1f))
        OutlinedTextField(skip, { skip = it }, label = { Text("Not these (NORAD ids)") }, singleLine = true, modifier = Modifier.weight(1f))
        Button(onClick = { engine.satnogs(s.on && name.isNotBlank(), name, ids()) }) { Text("Set") }
    }
    if (s.on || s.sent > 0) Text("${s.sent} sent, ${s.waiting} waiting" + (if (s.refused > 0) ", ${s.refused} refused" else "") + (if (s.error.isNotEmpty()) ". Last error: ${s.error}" else ""),
        color = Dim, fontSize = 12.sp)
}

/** CPU use, the sensitive 9k6 detector and the temperature: does this phone keep up? */
@Composable
private fun LoadText(st: Status) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val l = st.load
    if (l == null) Text("Measuring...", color = Dim, fontSize = 12.sp)
    else {
        val f = { s: String, a: Array<Any> -> s.format(java.util.Locale.ROOT, *a) }
        Text(f("App: %.0f %% of %d %% (100 %% = one core)", arrayOf(l.cpu, l.cores * 100)), fontSize = 14.sp)
        Text(f("Receiver: %.0f %%", arrayOf(l.dsp)) + if (st.dropped > 0) ", ${st.dropped} sample blocks lost" else ", nothing lost", color = Dim, fontSize = 12.sp)
        Text(if (l.seqDone == 0L) "Sensitive 9k6 detector: not used yet"
            else f("Sensitive 9k6 detector: %.0f %%", arrayOf(l.seq)) + (l.seqMs?.let { f(", %.0f ms per piece", arrayOf(it)) } ?: "") + ", ${l.seqDone} pieces, ${l.seqSkipped} skipped",
            color = Dim, fontSize = 12.sp)
        l.mem?.let { m ->
            Text(f("Memory: %.0f MB", arrayOf(m)) + (l.memPeak?.let { f(", at most %.0f MB so far", arrayOf(it)) } ?: "")
                + (if (l.memFree != null && l.memTotal != null) f("; free on the phone: %.1f of %.1f GB", arrayOf(l.memFree / 1024, l.memTotal / 1024)) else ""),
                color = Dim, fontSize = 12.sp)
        }
    }
    // the status changes several times a second, the battery is read anew with the load only
    remember(l) { readBattery(ctx) }?.let { b ->
        val t = when (b.thermal) { null, 0 -> ""; 1 -> ", slightly warm"; 2 -> ", warm"; else -> ", hot: the phone slows down" }
        Text("Battery: %.0f °C".format(java.util.Locale.ROOT, b.tempC) + t, color = Dim, fontSize = 12.sp)
    }
}

/** The licences of everything in the app (assets/licenses.txt, made by tools/make_licenses.py in CI) */
@Composable
private fun LicencesDialog(onClose: () -> Unit) {
    val ctx = androidx.compose.ui.platform.LocalContext.current
    val text = remember {
        runCatching { ctx.assets.open("licenses.txt").bufferedReader().use { it.readText() } }
            .getOrDefault("SatHunterSDR is free software under the GNU GPL v3.0 or later.\n" +
                "Source and licences: https://github.com/z2labs/SatHunter-SDR")
    }
    androidx.compose.material3.AlertDialog(
        onDismissRequest = onClose,
        confirmButton = { androidx.compose.material3.TextButton(onClick = onClose) { Text("Close") } },
        title = { Text("Open-source licences") },
        text = {
            // 300 kB of text: a lazy list of lines, not one Text
            val lines = remember(text) { text.lines() }
            androidx.compose.foundation.lazy.LazyColumn(Modifier.heightIn(max = 480.dp)) {
                items(lines.size) { i ->
                    Text(lines[i], fontSize = 10.sp, fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace, lineHeight = 12.sp)
                }
            }
        },
    )
}


/** The ESP32's firmware against the one bundled in the app, with an install button. */
@Composable
private fun EspFirmwareRow(e: io.z2labs.sathunter.EspState, onInstall: () -> Unit) {
    var ask by remember { mutableStateOf(false) }
    Column(Modifier.padding(top = 6.dp)) {
        if (e.chip.isNotEmpty()) {
            Text(
                "ESP32-${e.chip} · firmware ${e.firmware.ifEmpty { "unknown" }}" +
                    if (e.bundledRevision.isNotEmpty()) " · in the app: ${e.bundledDate} ${e.bundledRevision}" + if (e.bundledCurrent) " (installed)" else "" else " · no firmware in the app for this chip",
                color = Dim, fontSize = 12.sp,
            )
        }
        if (e.flashing) {
            Text(e.flashStage, fontSize = 12.sp)
            LinearProgressIndicator(progress = { e.flashProgress }, modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp))
            Text("Keep the board plugged in. Android may ask again for USB permission while the board restarts.", color = Dim, fontSize = 12.sp)
        } else {
            if (e.flashError.isNotEmpty()) Text("Install failed: ${e.flashError}", color = androidx.compose.ui.graphics.Color(0xFFFF6B6B), fontSize = 12.sp)
            else if (e.flashDone && e.flashStage == "Firmware installed") Text("Firmware installed.", fontSize = 12.sp)
            if (e.offer == "install") {
                Text("An ESP32 is plugged in, but no ESP-SDR firmware answers on it.", color = Dim, fontSize = 12.sp)
                Button(onClick = { ask = true }, modifier = Modifier.padding(top = 4.dp)) { Text("Install ESP-SDR") }
            } else if (e.chip.isNotEmpty() && e.bundledRevision.isNotEmpty()) {
                Button(onClick = { ask = true }, modifier = Modifier.padding(top = 4.dp)) {
                    Text(if (e.bundledCurrent) "Reinstall firmware" else "Install firmware ${e.bundledRevision}")
                }
            }
        }
    }
    if (ask) {
        AlertDialog(
            onDismissRequest = { ask = false },
            title = { Text("Install ESP-SDR firmware?") },
            text = {
                Text(
                    (if (e.chip.isEmpty()) "The board gets the ESP-SDR firmware for its chip" else "The ESP32-${e.chip} gets ESP-SDR ${e.bundledDate} ${e.bundledRevision}") +
                        " (github.com/ESPARGOS/esp-sdr) over this USB cable. It takes about a minute; the board restarts twice. Its current firmware is overwritten.",
                )
            },
            confirmButton = { TextButton(onClick = { ask = false; onInstall() }) { Text("Install") } },
            dismissButton = { TextButton(onClick = { ask = false }) { Text("Cancel") } },
        )
    }
}
