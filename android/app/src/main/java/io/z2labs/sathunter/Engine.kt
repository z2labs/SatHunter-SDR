package io.z2labs.sathunter

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

/** A satellite downlink in the shown span, as received now (Doppler included). */
data class Marker(
    val norad: Long,
    val name: String,
    val freq: Double,
    /** Linear transponder passband (0 when a single frequency) */
    val low: Double,
    val high: Double,
    val mode: String,
    val el: Double,
    val selected: Boolean,
    /** SatNOGS transmitter UUID of this downlink */
    val tx: String = "",
    /** The pass it is in: AOS, LOS, time of the maximum (unix s) and the maximum elevation (0 = unknown) */
    val aos: Double = 0.0,
    val los: Double = 0.0,
    val tmax: Double = 0.0,
    val maxEl: Double = 0.0,
    /** Where it is in that pass: 0 at AOS, 1 at LOS, -1 unknown */
    val frac: Double = -1.0,
    /** Still climbing (before its maximum elevation) */
    val rising: Boolean = true,
)

/** Lab link (debug mode): where the PC finds the phone, and what it is doing */
data class LabState(
    val port: Int,
    val pin: String,
    val ips: List<String>,
    val phase: String,
    val step: Int,
    val total: Int,
    val detail: String,
    val client: String,
    val log: List<String>,
)

/** IQ recording in progress */
/** How busy the phone is with the receiver; percent of one core. [seqMs]: the sensitive 9k6 detector's time per piece */
data class Load(val cpu: Double, val cores: Int, val dsp: Double, val seq: Double, val seqMs: Double?, val seqDone: Long, val seqSkipped: Long,
    /** MB: used by the app, the most it used, free on the phone, all; null where Android does not tell */
    val mem: Double?, val memPeak: Double?, val memFree: Double?, val memTotal: Double?) {
    fun short() = "cpu %.0f %% of %d %%".format(java.util.Locale.ROOT, cpu, cores * 100) + (mem?.let { "  mem %.0f MB".format(java.util.Locale.ROOT, it) } ?: "")
}

/** Decoded frames to SatNOGS DB (off by default). [skip]: NORAD ids left out */
data class SatnogsState(val on: Boolean = false, val source: String = "", val skip: List<Long> = emptyList(),
    val waiting: Int = 0, val sent: Long = 0, val refused: Long = 0, val error: String = "")

data class Rec(val name: String, val secs: Double, val bytes: Long, val dropped: Long)

/** Field test in progress */
data class FieldRun(val name: String, val secs: Double, val iqBytes: Long, val frames: Long, val maxEl: Double)

/** One decoded APRS / AX.25 frame */
data class AprsFrame(val n: Long, val time: Double, val tnc2: String, val src: String, val info: String, val lat: Double?, val lon: Double?,
    /** NORAD number of the satellite selected when the frame came (0 = none) */
    val sat: Long = 0,
    /** From the whole-band receiver: not on the tuned frequency */
    val band: Boolean = false,
)
/** SSTV decoder: on, the picture being received, how many finished */
/** 9600 bd G3RUH FSK decoder (its frames are in the AX.25 list with the APRS ones) */
data class FskState(val on: Boolean = false, val count: Long = 0, val badCrc: Long = 0, val baud: Double = 9600.0) {
    /** "9k6", "1k0", "4k8", "19k2" */
    val label: String get() = "%.1f".format(java.util.Locale.ROOT, baud / 1000).replace('.', 'k')
}

/** LoRa decoder (its frames are in the same list as the AX.25 ones) */
data class LoraState(
    val on: Boolean = false, val count: Long = 0, val badCrc: Long = 0, val badHeader: Long = 0,
    val sf: Int = 10, val bw: Double = 250_000.0, val cr: Int = 1, val label: String = "SF10/250k",
    val lastSnr: Double? = null, val rateOk: Boolean = true,
)
/** HUNITY / MRC-100 / SMOG decoder (RA FEC, all four rates at once; frames in the AX.25 list) */
data class SmogState(val on: Boolean = false, val variant: String = "MRC-100", val count: Long = 0, val bad: Long = 0, val rate: Double = 0.0, val signals: Long = 0) {
    val name: String get() = if (variant == "MRC-100") "HUNITY" else variant
    /** "HUNITY 5k", "HUNITY 1k25"; the name alone before the first frame */
    val label: String get() = if (rate <= 0) name else "$name " + rateLabel(rate)
}

/** BPSK decoder (Costas loop + Gardner clock; AX.25 G3RUH or CCSDS framing; frames in the AX.25 list) */
data class BpskState(
    val on: Boolean = false, val baud: Double = 2400.0, val framing: String = "G3RUH", val count: Long = 0, val bad: Long = 0,
    val locked: Boolean = false, val carrierHz: Double = 0.0,
) {
    /** "BPSK 2k4", "BPSK 9k6" */
    val label: String get() = "BPSK " + rateLabel(baud)
    val framingName: String get() = when (framing) {
        "CCSDS-DIFF" -> "CCSDS concatenated, differential"
        "CCSDS" -> "CCSDS concatenated"
        else -> "AX.25 G3RUH"
    }
}

/** GomSpace AX100 "ASM + Golay" burst decoder (FORESAIL-1p; frames in the AX.25 list) */
data class Ax100State(val on: Boolean = false, val baud: Double = 9600.0, val count: Long = 0, val bad: Long = 0, val bursts: Long = 0) {
    val label: String get() = "AX100 " + rateLabel(baud)
}
/** A picture out of Geoscan packets: parts received, of how many (known once the last one came) */
data class GeoscanPicture(val sat: String, val file: String, val time: Double, val parts: Int, val total: Int?)
/** Geoscan burst decoder: 9k6 CC1125 framing (GEOSCAN-EDELVEIS, Geoscan-1 .. -6 ...) or Hors 1's 38k4
 *  coded frames (frames in the AX.25 list). label: "Geoscan 9k6" / "Hors 38k4"; telemetry: the last
 *  beacon in words (Hors 1: docs/HORS.md), null without one */
data class GeoscanState(val on: Boolean = false, val baud: Double = 9600.0, val label: String = "Geoscan 9k6", val count: Long = 0, val bad: Long = 0, val bursts: Long = 0,
    val telemetry: String? = null, val picture: GeoscanPicture? = null)
/** USP decoder (SPUTNIX / Geoscan GMSK: Viterbi + RS, 1k2 .. 9k6 at once; frames in the AX.25 list).
 *  label: "USP 9k6" (the rate of the last frame, before that the one SatNOGS lists) */
data class UspState(val on: Boolean = false, val label: String = "USP", val count: Long = 0, val bad: Long = 0, val rate: Double = 0.0)
/** Decoder of one family of satellites: HADES-SA, or Mobitex-NX of TU Berlin (TECHNOSAT ...) */
data class SpecialState(val on: Boolean = false, val label: String = "", val count: Long = 0)
/** Whole-band receiver: frames, channels open now, its share of one core, blocks left out */
data class WholeBandState(val on: Boolean = false, val count: Long = 0, val open: Int = 0, val loadPct: Double = 0.0, val skipped: Long = 0)
/** Interference suppression: noise blanker, notches on stationary (terrestrial) carriers */
data class Notch(val hz: Double, val manual: Boolean, val db: Double)
data class RfiState(
    val nb: Boolean = true, val nbThresholdDb: Double = 12.0, val blankedPct: Double = 0.0, val impulses: Long = 0,
    val autoNotch: Boolean = true, val manual: List<Double> = emptyList(), val notches: List<Notch> = emptyList(), val carriers: Int = 0,
)

/** 1250 -> "1k25", 2500 -> "2k5", 5000 -> "5k", 12500 -> "12k5" */
fun rateLabel(baud: Double): String {
    val k = java.math.BigDecimal.valueOf(baud / 1000).stripTrailingZeros().toPlainString()
    return if (k.contains('.')) k.replace('.', 'k') else "${k}k"
}

data class SstvState(val on: Boolean = false, val mode: String? = null, val rows: Int = 0, val height: Int = 0, val count: Long = 0)

/** A station on the map (from a decoder plugin or a decoded APRS position) */
data class Pin(val lat: Double, val lon: Double, val label: String, val time: Double)

data class AprsState(val on: Boolean = false, val count: Long = 0, val badCrc: Long = 0, val frames: List<AprsFrame> = emptyList(),
    /** Frames of the satellite selected now (among the last 200) */
    val countSat: Long = 0,
)

data class EspState(
    val chip: String = "",
    val firmware: String = "",
    val stream: Boolean = false,
    val bundledRevision: String = "",
    val bundledDate: String = "",
    val bundledCurrent: Boolean = false,
    val flashStage: String = "",
    val flashProgress: Float = 0f,
    val flashError: String = "",
    val flashDone: Boolean = true,
    val flashing: Boolean = false,
    /** "install" (no ESP-SDR on the board), "update" (the app has a newer one) or "" */
    val offer: String = "",
    /** The board keeps reconnecting (power): the app waits until it stays */
    val unstable: Boolean = false,
)

data class Status(
    val running: Boolean = false,
    val source: String = "demo",
    val centerHz: Double = 100e6,
    val vfoHz: Double = 100e6,
    val rate: Double = 2.4e6,
    val mode: String = "WFM",
    val bw: Double = 180e3,
    val gain: Double? = null,
    val levelDb: Double = -120.0,
    val bins: Int = 2048,
    val specCenterHz: Double = 100e6,
    val specRate: Double = 2.4e6,
    val timeShift: Double = 0.0,
    val lat: Double = 47.4979,
    val lon: Double = 19.0402,
    val altM: Double = 120.0,
    val locator: String = "",
    val followGps: Boolean = true,
    val sourceName: String = "",
    val sourceStatus: String = "",
    val devices: List<String> = emptyList(),
    val rates: List<Double> = emptyList(),
    val gains: List<Double> = emptyList(),
    val centerTuning: Boolean = false,
    val biasTee: Boolean = false,
    val hasBiasTee: Boolean = false,
    val ppm: Double = 0.0,
    val decimation: Int = 1,
    /// Sample blocks the DSP could not keep up with (since the source started)
    val dropped: Long = 0,
    val load: Load? = null,
    val markers: List<Marker> = emptyList(),
    val recording: Rec? = null,
    val field: FieldRun? = null,
    val debugMode: Boolean = false,
    val labPin: String = "",
    /** Update requests from the lab link (counter) and their channel */
    val updateReq: Long = 0,
    /** The lab link asks for a screenshot (counter) */
    val screenshotReq: Long = 0,
    val updatePrerelease: Boolean = true,
    /** The ESP32 on the Serial/JTAG port: chip, firmware, the bundled firmware, an install's progress */
    val esp: EspState = EspState(),
    /** The source sends snapshots (ESP32 bursts): spectrum and waterfall only */
    val spectrumOnly: Boolean = false,
    val aprs: AprsState = AprsState(),
    /** Decoder plugins on, and their last output lines (text, map pins) */
    val pluginsOn: Boolean = true,
    val plugins: List<String> = emptyList(),
    /** Map pins from the plugins, latest per station */
    val pins: List<Pin> = emptyList(),
    /** Terrestrial APRS mode (fixed frequency, no tracking) and its frequency */
    val groundAprs: Boolean = false,
    val fsk: FskState = FskState(),
    val lora: LoraState = LoraState(),
    val smog: SmogState = SmogState(),
    val bpsk: BpskState = BpskState(),
    val ax100: Ax100State = Ax100State(),
    val wholeBand: WholeBandState = WholeBandState(),
    val usp: UspState = UspState(),
    val special: SpecialState = SpecialState(),
    val geoscan: GeoscanState = GeoscanState(),
    val rfi: RfiState = RfiState(),
    val groundAprsHz: Double = 144.8e6,
    val satnogs: SatnogsState = SatnogsState(),
    /** The selected satellite sets mode and decoder */
    val autoDemod: Boolean = true,
    val sstv: SstvState = SstvState(),
    /** null when the lab link is off */
    val lab: LabState? = null,
)

data class PassInfo(
    val always: Boolean,
    val aos: Double,
    val los: Double,
    val tmax: Double,
    val maxEl: Double,
    val aosAz: Double,
    val losAz: Double,
)

data class SatRow(
    val norad: Long,
    val name: String,
    val hu: Boolean,
    val fav: Boolean,
    val pass: PassInfo,
    val freq: Double,
    val modes: String,
    val bands: String,
    /** SatNOGS: share of good observations of its best transmitter (%), and how many */
    val success: Double = 0.0,
    val good: Int = 0,
)

data class FilterState(
    val bands: Set<String> = setOf("TwoM", "SeventyCm", "SBand", "ThirteenCm"),
    val amateurOnly: Boolean = true,
    val activeOnly: Boolean = true,
    val heardOnly: Boolean = true,
    val favouritesOnly: Boolean = false,
    val minEl: Double = 5.0,
    val search: String = "",
    /** "pass" = next pass first, "health" = best heard on SatNOGS first */
    val sort: String = "pass",
) {
    fun toJson(): JSONObject = JSONObject()
        .put("bands", JSONArray(bands.toList()))
        .put("amateur_only", amateurOnly)
        .put("active_only", activeOnly)
        .put("heard_only", heardOnly)
        .put("favourites_only", favouritesOnly)
        .put("min_el", minEl)
        .put("search", search)
        .put("sort", sort)
}

data class BandInfo(val id: String, val name: String)

data class SatList(
    val now: Double = 0.0,
    val rows: List<SatRow> = emptyList(),
    val satellites: Int = 0,
    val transmitters: Int = 0,
    val status: String = "",
    val busy: Boolean = false,
    val progress: Pair<Int, Int>? = null,
    val ageHours: Double? = null,
    val filter: FilterState = FilterState(),
    val bands: List<BandInfo> = emptyList(),
)

data class TxInfo(
    val uuid: String,
    val description: String,
    val mode: String,
    val freq: Double,
    val low: Double,
    val high: Double,
    val baud: Double,
    val active: Boolean,
    val matches: Boolean,
)

data class TrackData(val t0: Double, val t1: Double, val step: Double, val tmax: Double, val az: FloatArray, val el: FloatArray)

data class OtherSat(val name: String, val az: Double, val el: Double)

data class SatDetail(
    val norad: Long,
    val name: String,
    val hungarian: Boolean,
    val favourite: Boolean,
    val tx: List<TxInfo>,
    val selectedTx: String?,
    val az: Double?,
    val el: Double?,
    val rangeKm: Double?,
    val pass: PassInfo?,
    val track: TrackData?,
    val others: List<OtherSat>,
    val tracking: Boolean,
    val userOffset: Double,
    val dopplerHz: Double,
    val rxHz: Double,
    val now: Double,
    val simulated: Boolean,
    /** Sub-satellite point (lat, lon, height km) and the ground track (lat, lon), -15 ... +90 min */
    val sub: Triple<Double, Double, Double>? = null,
    val ground: List<Pair<Double, Double>> = emptyList(),
)

/** Talks to the Rust engine: commands, and polled state for the UI. */
class Engine(dataDir: String) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val _status = MutableStateFlow(Status())
    private val _list = MutableStateFlow(SatList())
    private val _detail = MutableStateFlow<SatDetail?>(null)
    private val _error = MutableStateFlow<String?>(null)
    val status: StateFlow<Status> = _status
    val satList: StateFlow<SatList> = _list
    val detail: StateFlow<SatDetail?> = _detail
    val error: StateFlow<String?> = _error

    @Volatile var wantList = false
    private var poller: Job? = null

    // Tuning while dragging: the newest request wins, sent one at a time
    private val tuneReq = MutableStateFlow<Double?>(null)
    @Volatile private var lastTune = 0.0
    @Volatile private var lastTuneAt = 0L
    // Moving the received span (dragging the spectrum): same scheme for the centre frequency
    private val centerReq = MutableStateFlow<Double?>(null)
    @Volatile private var lastCenter = 0.0
    @Volatile private var lastCenterAt = 0L

    init {
        Native.init(dataDir)
        utcOffset()
        scope.launch {
            centerReq.collect { hz ->
                if (hz != null) {
                    cmd("center", JSONObject().put("hz", hz))
                    refreshStatus()
                }
            }
        }
        scope.launch {
            tuneReq.collect { hz ->
                if (hz != null) {
                    cmd("tune", JSONObject().put("hz", hz))
                    refreshStatus()
                }
            }
        }
    }

    /** VFO including a tune request still on its way. */
    fun currentVfo(): Double =
        if (System.currentTimeMillis() - lastTuneAt < 1000) lastTune else _status.value.vfoHz

    /** Hardware centre including a request still on its way. */
    fun currentCenter(): Double =
        if (System.currentTimeMillis() - lastCenterAt < 1000) lastCenter else _status.value.centerHz

    fun centerSmooth(hz: Double) {
        lastCenter = hz
        lastCenterAt = System.currentTimeMillis()
        centerReq.value = hz
    }

    fun tuneSmooth(hz: Double) {
        lastTune = hz
        lastTuneAt = System.currentTimeMillis()
        tuneReq.value = hz
    }

    fun startPolling() {
        if (poller != null) return
        poller = scope.launch {
            var k = 0
            while (isActive) {
                refreshStatus()
                refreshDetail()
                if (wantList && k % 4 == 0) refreshList()
                if (k % 4 == 0) { refreshSstv(); refreshGeoscan() }
                k++
                delay(250)
            }
        }
    }

    fun stopPolling() {
        poller?.cancel()
        poller = null
    }

    /** Sends a command; a failure is shown to the user. */
    fun cmd(name: String, args: JSONObject = JSONObject()): JSONObject {
        args.put("cmd", name)
        val r = try {
            JSONObject(Native.command(args.toString()))
        } catch (e: Exception) {
            JSONObject().put("ok", false).put("error", e.message ?: "error")
        }
        if (!r.optBoolean("ok")) _error.value = r.optString("error")
        return r
    }

    fun clearError() {
        _error.value = null
    }

    fun async(name: String, args: JSONObject = JSONObject(), then: (() -> Unit)? = null) {
        scope.launch {
            cmd(name, args)
            refreshStatus()
            then?.invoke()
        }
    }

    fun start() = async("start")
    fun source(id: String) = async("source", JSONObject().put("id", id))
    fun espFlash() = async("esp_flash")
    fun usbAttach(fd: Int, vid: Int, pid: Int, product: String) =
        async("usb_attach", JSONObject().put("fd", fd).put("vid", vid).put("pid", pid).put("product", product))
    fun usbDetach(vid: Int, pid: Int) = async("usb_detach", JSONObject().put("vid", vid).put("pid", pid))
    fun stop() = async("stop")
    fun tune(hz: Double) = async("tune", JSONObject().put("hz", hz))
    fun mode(m: String) = async("mode", JSONObject().put("mode", m))
    fun bandwidth(hz: Double) = async("bandwidth", JSONObject().put("hz", hz))
    fun gain(db: Double?) = async("gain", JSONObject().put("db", db ?: JSONObject.NULL))
    fun rate(hz: Double) = async("rate", JSONObject().put("hz", hz))
    fun fft(size: Int) = async("fft", JSONObject().put("size", size))
    fun station(lat: Double, lon: Double, alt: Double?) =
        async("station", JSONObject().put("lat", lat).put("lon", lon).put("alt_m", alt ?: JSONObject.NULL))
    fun locator(loc: String) = async("locator", JSONObject().put("loc", loc))
    fun gps(lat: Double, lon: Double, alt: Double) = async("gps", JSONObject().put("lat", lat).put("lon", lon).put("alt_m", alt))
    fun followGps(on: Boolean) = async("follow_gps", JSONObject().put("on", on))
    fun centerTuning(on: Boolean) = async("center_tuning", JSONObject().put("on", on))
    fun biasTee(on: Boolean) = async("bias_tee", JSONObject().put("on", on))
    fun ppm(ppm: Double) = async("ppm", JSONObject().put("ppm", ppm))
    fun debugMode(on: Boolean) { if (on) utcOffset(); async("debug_mode", JSONObject().put("on", on)) }
    fun labPin(pin: String) = async("lab_pin", JSONObject().put("pin", pin))
    /** Local time in the lab log: the zone's offset now (sent again when the lab link is switched on). */
    fun utcOffset() = async("utc_offset", JSONObject().put("minutes",
        java.util.TimeZone.getDefault().getOffset(System.currentTimeMillis()) / 60_000))
    fun aprs(on: Boolean) = async("aprs", JSONObject().put("on", on))
    fun aprsClear() = async("aprs_clear")
    fun autoDemod(on: Boolean) = async("auto_demod", JSONObject().put("on", on))
    fun satnogs(on: Boolean, source: String? = null, skip: List<Long>? = null) = async("satnogs", JSONObject().put("on", on).apply {
        source?.let { put("source", it) }
        skip?.let { put("skip", org.json.JSONArray(it)) }
    })
    fun plugins(on: Boolean) = async("plugins", JSONObject().put("on", on))
    fun sstv(on: Boolean) = async("sstv", JSONObject().put("on", on))
    fun fsk9k6(on: Boolean) = async("fsk9k6", JSONObject().put("on", on))
    fun fsk(on: Boolean, baud: Double) = async("fsk9k6", JSONObject().put("on", on).put("baud", baud))
    fun lora(on: Boolean, sf: Int? = null, bw: Double? = null) = async("lora", JSONObject().put("on", on).apply {
        if (sf != null) put("sf", sf)
        if (bw != null) put("bw", bw)
    })
    fun smog(on: Boolean, variant: String? = null) = async("smog", JSONObject().put("on", on).apply { if (variant != null) put("variant", variant) })
    fun bpsk(on: Boolean, baud: Double? = null, framing: String? = null) = async("bpsk", JSONObject().put("on", on).apply {
        if (baud != null) put("baud", baud)
        if (framing != null) put("framing", framing)
    })
    fun ax100(on: Boolean, baud: Double? = null) = async("ax100", JSONObject().put("on", on).apply { if (baud != null) put("baud", baud) })
    fun usp(on: Boolean) = async("usp", JSONObject().put("on", on))
    fun wholeBand(on: Boolean) = async("whole_band", JSONObject().put("on", on))
    fun geoscan(on: Boolean, baud: Double? = null) = async("geoscan", JSONObject().put("on", on).apply { if (baud != null) put("baud", baud) })
    fun rfi(nb: Boolean? = null, nbThresholdDb: Double? = null, autoNotch: Boolean? = null) = async("rfi", JSONObject().apply {
        if (nb != null) put("nb", nb)
        if (nbThresholdDb != null) put("nb_threshold_db", nbThresholdDb)
        if (autoNotch != null) put("auto_notch", autoNotch)
    })
    fun notchAdd(hz: Double) = async("notch_add", JSONObject().put("hz", hz))
    fun notchRemove(hz: Double) = async("notch_remove", JSONObject().put("hz", hz))
    fun notchClear() = async("notch_clear")
    fun groundAprs(on: Boolean, hz: Double? = null) = async("ground_aprs", JSONObject().put("on", on).apply { if (hz != null) put("hz", hz) })

    /** The SSTV picture being received (or the last one), refreshed by the poller while SSTV is on. */
    private val _sstvPic = MutableStateFlow<android.graphics.Bitmap?>(null)
    val sstvPic: StateFlow<android.graphics.Bitmap?> = _sstvPic
    private var sstvSeen = Pair(-1, -1L)

    /** The Geoscan picture as far as it can be drawn, redrawn while parts come in (at most every 5 s) */
    private val _geoscanPic = MutableStateFlow<android.graphics.Bitmap?>(null)
    val geoscanPic: StateFlow<android.graphics.Bitmap?> = _geoscanPic
    private var geoscanSeen: Pair<String, Int>? = null
    private var geoscanJob: Job? = null

    private fun refreshGeoscan() {
        val p = _status.value.geoscan.picture ?: return
        val key = Pair("${p.sat} ${p.file}", p.parts)
        if (key == geoscanSeen || geoscanJob?.isActive == true) return
        if (key.first != geoscanSeen?.first) _geoscanPic.value = null
        geoscanSeen = key
        // drawing takes up to a second: not on the status poller
        geoscanJob = scope.launch {
            rgbBitmap("""{"cmd":"geoscan_image"}""")?.let { _geoscanPic.value = it }
            delay(5000)
        }
    }

    private fun rgbBitmap(cmd: String): android.graphics.Bitmap? {
        val j = try { JSONObject(Native.command(cmd)) } catch (_: Exception) { return null }
        if (!j.optBoolean("ok")) return null
        val w = j.optInt("width"); val h = j.optInt("height")
        val rgb = try { android.util.Base64.decode(j.optString("rgb"), android.util.Base64.DEFAULT) } catch (_: Exception) { return null }
        if (w <= 0 || h <= 0 || rgb.size < w * h * 3) return null
        val px = IntArray(w * h) { k -> (0xFF shl 24) or ((rgb[3 * k].toInt() and 0xFF) shl 16) or ((rgb[3 * k + 1].toInt() and 0xFF) shl 8) or (rgb[3 * k + 2].toInt() and 0xFF) }
        return android.graphics.Bitmap.createBitmap(px, w, h, android.graphics.Bitmap.Config.ARGB_8888)
    }

    private fun refreshSstv() {
        val s = _status.value.sstv
        if (!s.on) return
        val key = Pair(s.rows, s.count)
        if (key == sstvSeen) return
        sstvSeen = key
        rgbBitmap("""{"cmd":"sstv_image","current":true}""")?.let { _sstvPic.value = it }
    }
    fun decimation(factor: Int) = async("decimation", JSONObject().put("factor", factor))
    fun battery(b: io.z2labs.sathunter.ui.Battery) = async(
        "battery", JSONObject().put("pct", b.pct).put("volts", b.volts).put("temp_c", b.tempC).put("charging", b.charging)
            .apply { b.thermal?.let { put("thermal", it) } },
    )
    /** Network and free storage for the system statistics (NetStats.kt) */
    fun device(net: JSONObject, storageFreeMb: Double) = async("device", JSONObject().put("net", net).put("storage_free_mb", storageFreeMb))
    fun app(version: String, rev: String) = async("app", JSONObject().put("version", version).put("rev", rev))
    fun screenshotDone(n: Long) = async("screenshot_done", JSONObject().put("n", n))
    fun filter(f: FilterState) = async("filter", JSONObject().put("filter", f.toJson())) { refreshList() }
    fun favourite(norad: Long, on: Boolean) = async("favourite", JSONObject().put("norad", norad).put("on", on)) { refreshList() }
    fun satUpdate() = async("sat_update")
    fun select(norad: Long, tx: String? = null) =
        async("sat_select", JSONObject().put("norad", norad).put("tx", tx ?: JSONObject.NULL)) { refreshDetail() }
    fun track(on: Boolean) = async("sat_track", JSONObject().put("on", on))
    fun resetOffset() = async("sat_reset_offset")
    fun simulate() = async("simulate")
    fun realTime() = async("real_time")

    fun refreshNow() = refreshStatus()

    private fun refreshStatus() {
        val j = try { JSONObject(Native.command("""{"cmd":"status"}""")) } catch (_: Exception) { return }
        if (!j.optBoolean("ok")) return
        val st = j.optJSONObject("station")
        val recent = System.currentTimeMillis() - lastTuneAt < 400
        val recentCenter = System.currentTimeMillis() - lastCenterAt < 400
        val centered = j.optBoolean("center_tuning")
        _status.value = Status(
            running = j.optBoolean("running"),
            source = j.optString("source"),
            centerHz = if (recentCenter) lastCenter else j.optDouble("center_hz"),
            vfoHz = if (recent) lastTune else if (recentCenter && centered) lastCenter else j.optDouble("vfo_hz"),
            centerTuning = centered,
            biasTee = j.optBoolean("bias_tee"),
            hasBiasTee = j.optBoolean("has_bias_tee"),
            ppm = j.optDouble("ppm", 0.0),
            decimation = j.optInt("decimation", 1),
            dropped = j.optLong("dropped", 0),
            load = j.optJSONObject("load")?.takeIf { it.has("cpu_pct") }?.let { l ->
                val o = { k: String -> if (l.isNull(k)) null else l.optDouble(k) }
                Load(l.optDouble("cpu_pct"), l.optInt("cores"), l.optDouble("dsp_pct"), l.optDouble("seq_pct"),
                    if (l.isNull("seq_ms")) null else l.optDouble("seq_ms"), l.optLong("seq_done"), l.optLong("seq_skipped"),
                    o("mem_mb"), o("mem_peak_mb"), o("mem_free_mb"), o("mem_total_mb"))
            },
            rate = j.optDouble("rate"),
            mode = j.optString("mode"),
            bw = j.optDouble("bw"),
            gain = if (j.isNull("gain")) null else j.optDouble("gain"),
            levelDb = j.optDouble("level_db", -120.0),
            bins = j.optInt("bins", 2048),
            specCenterHz = j.optDouble("spectrum_center_hz").let { if (it == 0.0 || it.isNaN()) j.optDouble("center_hz") else it },
            specRate = j.optDouble("spectrum_rate").let { if (it == 0.0 || it.isNaN()) j.optDouble("rate") else it },
            timeShift = j.optDouble("time_shift", 0.0),
            lat = st?.optDouble("lat") ?: 47.4979,
            lon = st?.optDouble("lon") ?: 19.0402,
            altM = st?.optDouble("alt_m") ?: 120.0,
            locator = j.optString("locator"),
            followGps = j.optBoolean("follow_gps", true),
            debugMode = j.optBoolean("debug_mode"),
            labPin = j.optString("lab_pin"),
            updateReq = j.optLong("update_req", 0),
            screenshotReq = j.optLong("screenshot_req", 0),
            updatePrerelease = j.optBoolean("update_prerelease", true),
            spectrumOnly = j.optBoolean("spectrum_only"),
            esp = j.optJSONObject("esp")?.let { e ->
                val b = e.optJSONObject("bundled")
                val f = e.optJSONObject("flash")
                EspState(
                    chip = e.optString("chip"), firmware = e.optString("firmware"), stream = e.optBoolean("stream"),
                    bundledRevision = b?.optString("revision") ?: "", bundledDate = b?.optString("build_date") ?: "",
                    bundledCurrent = b?.optBoolean("current") ?: false,
                    flashStage = f?.optString("stage") ?: "", flashProgress = f?.optDouble("progress", 0.0)?.toFloat() ?: 0f,
                    flashError = f?.optString("error")?.takeIf { it.isNotEmpty() && it != "null" } ?: "",
                    flashDone = f?.optBoolean("done") ?: true, flashing = f != null && !f.optBoolean("done"),
                    offer = e.optString("offer").takeIf { it.isNotEmpty() && it != "null" } ?: "",
                    unstable = e.optBoolean("unstable"),
                )
            } ?: EspState(),
            autoDemod = j.optBoolean("auto_demod", true),
            satnogs = j.optJSONObject("satnogs")?.let { s ->
                val k = s.optJSONArray("skip")
                SatnogsState(s.optBoolean("on"), s.optString("source"), (0 until (k?.length() ?: 0)).map { k!!.optLong(it) },
                    s.optInt("waiting"), s.optLong("sent"), s.optLong("refused"), s.optString("error"))
            } ?: SatnogsState(),
            aprs = j.optJSONObject("aprs")?.let { a ->
                AprsState(
                    on = a.optBoolean("on"), count = a.optLong("count"), badCrc = a.optLong("bad_crc"), countSat = a.optLong("count_sat"),
                    frames = a.optJSONArray("frames")?.let { fa ->
                        (0 until fa.length()).mapNotNull { k ->
                            fa.optJSONObject(k)?.let { f ->
                                AprsFrame(
                                    f.optLong("n"), f.optDouble("time"), f.optString("tnc2"), f.optString("src"), f.optString("info"),
                                    if (f.isNull("lat")) null else f.optDouble("lat"), if (f.isNull("lon")) null else f.optDouble("lon"),
                                    sat = f.optLong("sat", 0), band = f.optBoolean("band"),
                                )
                            }
                        }
                    } ?: emptyList(),
                )
            } ?: AprsState(),
            sstv = j.optJSONObject("sstv")?.let { v ->
                val rx = v.optJSONObject("receiving")
                SstvState(on = v.optBoolean("on"), mode = rx?.optString("mode"), rows = rx?.optInt("rows") ?: 0, height = rx?.optInt("height") ?: 0, count = v.optLong("count"))
            } ?: SstvState(),
            pluginsOn = j.optJSONObject("plugins")?.optBoolean("on", true) ?: true,
            plugins = j.optJSONObject("plugins")?.optJSONArray("out")?.let { a ->
                (0 until a.length()).mapNotNull { k ->
                    a.optJSONObject(k)?.let { o ->
                        when (o.optString("kind")) {
                            "text" -> o.optString("text")
                            "map" -> "⌖ %.4f %.4f %s".format(o.optDouble("lat"), o.optDouble("lon"), o.optString("label"))
                            else -> o.optString("line")
                        }
                    }
                }
            } ?: emptyList(),
            groundAprs = j.optJSONObject("ground_aprs")?.optBoolean("on") ?: false,
            fsk = j.optJSONObject("fsk9k6")?.let { FskState(it.optBoolean("on"), it.optLong("count"), it.optLong("bad_crc"), it.optDouble("baud", 9600.0)) } ?: FskState(),
            lora = j.optJSONObject("lora")?.let {
                LoraState(
                    on = it.optBoolean("on"), count = it.optLong("count"), badCrc = it.optLong("bad_crc"), badHeader = it.optLong("bad_header"),
                    sf = it.optInt("sf", 10), bw = it.optDouble("bw", 250_000.0), cr = it.optInt("cr", 1), label = it.optString("label", "SF10/250k"),
                    lastSnr = if (it.isNull("last_snr")) null else it.optDouble("last_snr"), rateOk = it.optBoolean("rate_ok", true),
                )
            } ?: LoraState(),
            smog = j.optJSONObject("smog")?.let {
                SmogState(it.optBoolean("on"), it.optString("variant", "MRC-100"), it.optLong("count"), it.optLong("bad"), it.optDouble("rate", 0.0), it.optLong("signals"))
            } ?: SmogState(),
            bpsk = j.optJSONObject("bpsk")?.let {
                BpskState(
                    it.optBoolean("on"), it.optDouble("baud", 2400.0), it.optString("framing", "G3RUH"), it.optLong("count"), it.optLong("bad"),
                    it.optBoolean("locked"), it.optDouble("carrier_hz", 0.0),
                )
            } ?: BpskState(),
            ax100 = j.optJSONObject("ax100")?.let {
                Ax100State(it.optBoolean("on"), it.optDouble("baud", 9600.0), it.optLong("count"), it.optLong("bad"), it.optLong("bursts"))
            } ?: Ax100State(),
            wholeBand = j.optJSONObject("whole_band")?.let {
                WholeBandState(it.optBoolean("on"), it.optLong("count"), it.optInt("open"), it.optDouble("load_pct", 0.0), it.optLong("skipped"))
            } ?: WholeBandState(),
            usp = j.optJSONObject("usp")?.let {
                UspState(it.optBoolean("on"), it.optString("label", "USP"), it.optLong("count"), it.optLong("bad"), it.optDouble("rate", 0.0))
            } ?: UspState(),
            special = j.optJSONObject("special")?.let { SpecialState(it.optBoolean("on"), it.optString("label"), it.optLong("count")) } ?: SpecialState(),
            geoscan = j.optJSONObject("geoscan")?.let {
                GeoscanState(it.optBoolean("on"), it.optDouble("baud", 9600.0), it.optString("label", "Geoscan 9k6"), it.optLong("count"), it.optLong("bad"), it.optLong("bursts"),
                    if (it.isNull("telemetry")) null else it.optString("telemetry"),
                    it.optJSONObject("picture")?.let { p -> GeoscanPicture(p.optString("sat"), p.optString("file"), p.optDouble("time"), p.optInt("parts"), if (p.isNull("total")) null else p.optInt("total")) })
            } ?: GeoscanState(),
            rfi = j.optJSONObject("rfi")?.let { r ->
                RfiState(
                    nb = r.optBoolean("nb", true), nbThresholdDb = r.optDouble("nb_threshold_db", 12.0), blankedPct = r.optDouble("blanked_pct", 0.0),
                    impulses = r.optLong("impulses"), autoNotch = r.optBoolean("auto_notch", true),
                    manual = r.optJSONArray("manual")?.let { a -> (0 until a.length()).map { a.optDouble(it) } } ?: emptyList(),
                    notches = r.optJSONArray("notches")?.let { a ->
                        (0 until a.length()).mapNotNull { k -> a.optJSONObject(k)?.let { n -> Notch(n.optDouble("hz"), n.optBoolean("manual"), n.optDouble("db")) } }
                    } ?: emptyList(),
                    carriers = r.optJSONArray("carriers")?.length() ?: 0,
                )
            } ?: RfiState(),
            groundAprsHz = j.optJSONObject("ground_aprs")?.optDouble("hz", 144.8e6) ?: 144.8e6,
            pins = j.optJSONObject("plugins")?.optJSONArray("pins")?.let { a ->
                (0 until a.length()).mapNotNull { k ->
                    a.optJSONObject(k)?.let { o -> Pin(o.optDouble("lat"), o.optDouble("lon"), o.optString("label"), o.optDouble("time")) }
                }
            } ?: emptyList(),
            lab = j.optJSONObject("lab")?.takeIf { it.optBoolean("on") }?.let { l ->
                val ph = l.optJSONObject("phase")
                fun strs(name: String) = l.optJSONArray(name)?.let { a -> (0 until a.length()).map { a.optString(it) } } ?: emptyList()
                LabState(
                    port = l.optInt("port", 8765), pin = l.optString("pin"), ips = strs("ips"),
                    phase = ph?.optString("phase") ?: "", step = ph?.optInt("step") ?: 0, total = ph?.optInt("total") ?: 0,
                    detail = ph?.optString("detail") ?: "", client = l.optString("client"), log = strs("log"),
                )
            },
            field = j.optJSONObject("field")?.let { f ->
                FieldRun(f.optString("name"), f.optDouble("secs", 0.0), f.optLong("iq_bytes", 0), f.optLong("frames", 0), f.optDouble("max_el", 0.0))
            },
            recording = j.optJSONObject("recording")?.let { r ->
                Rec(r.optString("name"), r.optDouble("secs", 0.0), r.optLong("bytes", 0), r.optLong("dropped", 0))
            },
            markers = j.optJSONArray("markers")?.let { a ->
                (0 until a.length()).mapNotNull { k ->
                    a.optJSONObject(k)?.let { m ->
                        Marker(
                            norad = m.optLong("norad"), name = m.optString("name"), freq = m.optDouble("freq"),
                            low = m.optDouble("low", 0.0), high = m.optDouble("high", 0.0), mode = m.optString("mode"),
                            el = m.optDouble("el", 0.0), selected = m.optBoolean("selected"), tx = m.optString("tx"),
                            aos = m.optDouble("aos", 0.0), los = m.optDouble("los", 0.0), tmax = m.optDouble("tmax", 0.0),
                            maxEl = m.optDouble("max_el", 0.0), frac = m.optDouble("frac", -1.0), rising = m.optBoolean("rising", true),
                        )
                    }
                }
            } ?: emptyList(),
            sourceName = j.optString("source_name"),
            sourceStatus = j.optString("source_status"),
            devices = j.optJSONArray("devices")?.let { a -> (0 until a.length()).map { a.getString(it) } } ?: emptyList(),
            rates = j.optJSONArray("source_rates")?.let { a -> (0 until a.length()).map { a.getDouble(it) } } ?: emptyList(),
            gains = j.optJSONArray("source_gains")?.let { a -> (0 until a.length()).map { a.getDouble(it) } } ?: emptyList(),
        )
    }

    fun refreshList() {
        val j = try { JSONObject(Native.command("""{"cmd":"sat_list"}""")) } catch (_: Exception) { return }
        if (!j.optBoolean("ok")) return
        val rows = j.optJSONArray("rows") ?: JSONArray()
        val list = ArrayList<SatRow>(rows.length())
        for (k in 0 until rows.length()) {
            val r = rows.getJSONObject(k)
            list.add(
                SatRow(
                    norad = r.optLong("norad"),
                    name = r.optString("name"),
                    hu = r.optBoolean("hu"),
                    fav = r.optBoolean("fav"),
                    pass = pass(r.getJSONObject("pass")),
                    freq = r.optDouble("freq"),
                    modes = r.optString("modes"),
                    bands = r.optString("bands"),
                    success = r.optDouble("success", 0.0),
                    good = r.optInt("good", 0),
                )
            )
        }
        val f = j.optJSONObject("filter")
        val bandsArr = f?.optJSONArray("bands") ?: JSONArray()
        val filter = FilterState(
            bands = (0 until bandsArr.length()).map { bandsArr.getString(it) }.toSet(),
            amateurOnly = f?.optBoolean("amateur_only", true) ?: true,
            activeOnly = f?.optBoolean("active_only", true) ?: true,
            heardOnly = f?.optBoolean("heard_only", true) ?: true,
            favouritesOnly = f?.optBoolean("favourites_only", false) ?: false,
            minEl = f?.optDouble("min_el", 5.0) ?: 5.0,
            search = f?.optString("search", "") ?: "",
            sort = f?.optString("sort", "pass") ?: "pass",
        )
        val bi = j.optJSONArray("bands") ?: JSONArray()
        val stats = j.optJSONObject("stats")
        val pr = j.optJSONArray("progress")
        _list.value = SatList(
            now = j.optDouble("now"),
            rows = list,
            satellites = stats?.optInt("satellites") ?: 0,
            transmitters = stats?.optInt("transmitters") ?: 0,
            status = j.optString("status"),
            busy = j.optBoolean("busy"),
            progress = if (pr != null && pr.length() == 2) Pair(pr.getInt(0), pr.getInt(1)) else null,
            ageHours = if (j.isNull("age_hours")) null else j.optDouble("age_hours"),
            filter = filter,
            bands = (0 until bi.length()).map { val b = bi.getJSONObject(it); BandInfo(b.optString("id"), b.optString("name")) },
        )
    }

    private fun refreshDetail() {
        val j = try { JSONObject(Native.command("""{"cmd":"sat_detail"}""")) } catch (_: Exception) { return }
        if (!j.optBoolean("ok") || j.isNull("selected")) {
            _detail.value = null
            return
        }
        val txa = j.optJSONArray("tx") ?: JSONArray()
        val txs = (0 until txa.length()).map {
            val t = txa.getJSONObject(it)
            TxInfo(
                t.optString("uuid"), t.optString("description"), t.optString("mode"), t.optDouble("freq"),
                t.optDouble("low"), t.optDouble("high"), t.optDouble("baud", 0.0), t.optBoolean("active"), t.optBoolean("matches"),
            )
        }
        val look = j.optJSONObject("look")
        val tr = j.optJSONObject("track")
        val track = tr?.let {
            val pts = it.optJSONArray("pts") ?: JSONArray()
            val az = FloatArray(pts.length())
            val el = FloatArray(pts.length())
            for (k in 0 until pts.length()) {
                val p = pts.getJSONArray(k)
                az[k] = p.getDouble(0).toFloat()
                el[k] = p.getDouble(1).toFloat()
            }
            TrackData(it.optDouble("t0"), it.optDouble("t1"), it.optDouble("step", 10.0), it.optDouble("tmax"), az, el)
        }
        val oa = j.optJSONArray("others") ?: JSONArray()
        _detail.value = SatDetail(
            norad = j.optLong("selected"),
            name = j.optString("name"),
            hungarian = j.optBoolean("hungarian"),
            favourite = j.optBoolean("favourite"),
            tx = txs,
            selectedTx = if (j.isNull("selected_tx")) null else j.optString("selected_tx"),
            az = look?.optDouble("az"),
            el = look?.optDouble("el"),
            rangeKm = look?.optDouble("range_km"),
            pass = j.optJSONObject("pass")?.let { pass(it) },
            track = track,
            others = (0 until oa.length()).map { val o = oa.getJSONObject(it); OtherSat(o.optString("name"), o.optDouble("az"), o.optDouble("el")) },
            tracking = j.optBoolean("tracking"),
            userOffset = j.optDouble("user_offset", 0.0),
            dopplerHz = j.optDouble("doppler_hz", 0.0),
            rxHz = j.optDouble("rx_hz", 0.0),
            now = j.optDouble("now"),
            simulated = j.optBoolean("simulated"),
            sub = j.optJSONObject("sub")?.let { Triple(it.optDouble("lat"), it.optDouble("lon"), it.optDouble("alt_km")) },
            ground = j.optJSONArray("ground")?.let { a ->
                (0 until a.length()).mapNotNull { k -> a.optJSONArray(k)?.let { Pair(it.optDouble(0), it.optDouble(1)) } }
            } ?: emptyList(),
        )
    }

    private fun pass(p: JSONObject) = PassInfo(
        always = p.optBoolean("always"),
        aos = p.optDouble("aos"),
        los = p.optDouble("los"),
        tmax = p.optDouble("tmax"),
        maxEl = p.optDouble("max_el"),
        aosAz = p.optDouble("aos_az"),
        losAz = p.optDouble("los_az"),
    )
}
