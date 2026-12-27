package io.z2labs.sathunter

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.TrafficStats
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Process
import android.os.SystemClock
import org.json.JSONObject
import java.net.Inet4Address
import java.util.concurrent.TimeUnit

/**
 * The phone's Wi-Fi for the system statistics: signal, channel, the radio link's rate each way, what
 * this app really sends and receives, and five pings to the router. No network name (it is not
 * needed, and Android would tie it to the location permission).
 */
class NetStats(private val ctx: Context) {
    private var lastT = 0L
    private var lastRx = 0L
    private var lastTx = 0L

    /** The router last pinged, and whether it ever answered: some never answer pings, which is no loss */
    private var router = ""
    private var answers = false

    /** Takes about a second (the pings): not on the main thread */
    @Suppress("DEPRECATION") // the replacements only report changes, and the network may be one without internet
    fun read(): JSONObject {
        val o = JSONObject()
        val cm = ctx.getSystemService(ConnectivityManager::class.java)
        val wifi = cm?.allNetworks?.firstOrNull { cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true }
        o.put("wifi", wifi != null)

        val t = SystemClock.elapsedRealtime()
        val rx = TrafficStats.getUidRxBytes(Process.myUid())
        val tx = TrafficStats.getUidTxBytes(Process.myUid())
        if (lastT > 0 && t > lastT && rx >= lastRx && tx >= lastTx) {
            // bytes in ms: * 8 = kbit/s
            o.put("down_kbps", (rx - lastRx) * 8.0 / (t - lastT)).put("up_kbps", (tx - lastTx) * 8.0 / (t - lastT))
        }
        lastT = t; lastRx = rx; lastTx = tx
        if (wifi == null) return o

        ctx.getSystemService(WifiManager::class.java)?.connectionInfo?.let { w ->
            if (w.rssi > -127 && w.rssi < 0) o.put("rssi_dbm", w.rssi)
            if (w.frequency > 0) o.put("channel", channel(w.frequency))
            if (Build.VERSION.SDK_INT >= 29) {
                if (w.txLinkSpeedMbps > 0) o.put("link_up_mbps", w.txLinkSpeedMbps)
                if (w.rxLinkSpeedMbps > 0) o.put("link_down_mbps", w.rxLinkSpeedMbps)
            } else if (w.linkSpeed > 0) o.put("link_up_mbps", w.linkSpeed)
        }
        val gw = cm.getLinkProperties(wifi)?.routes?.firstOrNull { it.isDefaultRoute && it.gateway is Inet4Address }?.gateway?.hostAddress
        if (gw != null && gw != "0.0.0.0") {
            if (gw != router) { router = gw; answers = false }
            ping(gw)?.let { (loss, ms) ->
                if (loss < 100) answers = true
                if (answers) o.put("loss_pct", loss)
                ms?.let { o.put("ping_ms", it) }
            }
        }
        return o
    }

    private fun channel(mhz: Int) = when {
        mhz == 2484 -> 14
        mhz < 2500 -> (mhz - 2407) / 5
        mhz < 5950 -> (mhz - 5000) / 5
        else -> (mhz - 5950) / 5
    }

    /** (percent lost, mean ms); null when the ping program does not run */
    private fun ping(host: String): Pair<Double, Double?>? {
        val p = try {
            ProcessBuilder("/system/bin/ping", "-n", "-q", "-c", "5", "-i", "0.2", "-W", "1", host).redirectErrorStream(true).start()
        } catch (_: Exception) {
            return null
        }
        return try {
            // its few lines of output fit into the pipe: read after the end
            if (!p.waitFor(6, TimeUnit.SECONDS)) return null
            val s = p.inputStream.bufferedReader().readText()
            val loss = Regex("([0-9.]+)% packet loss").find(s)?.groupValues?.get(1)?.toDoubleOrNull() ?: return null
            Pair(loss, Regex("= [0-9.]+/([0-9.]+)/").find(s)?.groupValues?.get(1)?.toDoubleOrNull())
        } finally {
            p.destroy()
        }
    }
}
