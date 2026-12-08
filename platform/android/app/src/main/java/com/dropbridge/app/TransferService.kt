package com.dropbridge.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.os.IBinder
import androidx.core.app.NotificationCompat
import kotlinx.coroutines.*
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URL

/** Activity recreation leaves this owner and its single status observer running. */
class TransferService : Service() {
    private val observer = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private lateinit var manager: NotificationManager
    private fun notice(message: String, progress: Int? = null): Notification {
        val intent = Intent(this, DropBridgeActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val tap = PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE)
        return NotificationCompat.Builder(this, "transfer")
            .setSmallIcon(R.drawable.ic_stat_dropbridge).setContentTitle("DropBridge")
            .setContentText(message).setOnlyAlertOnce(true).setContentIntent(tap)
            .setProgress(if (progress == null) 0 else 100, progress ?: 0, false)
            .setOngoing(true).build()
    }

    private fun snapshot(base: URL, path: String): JSONObject {
        val connection = URL(base, path).openConnection(Proxy.NO_PROXY) as HttpURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.connectTimeout = 2000
            connection.readTimeout = 2500
            connection.setRequestProperty("x-dropbridge-token", base.ref.removePrefix("token="))
            return JSONObject(connection.inputStream.bufferedReader().use { it.readText() })
        } finally { connection.disconnect() }
    }

    override fun onCreate() {
        super.onCreate()
        manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(NotificationChannel("transfer", "傳輸與收件", NotificationManager.IMPORTANCE_LOW))
        startForeground(1, notice("讀取傳輸狀態中"))
        observer.launch {
            var last: Pair<String, Int?>? = null
            while (isActive) {
                if (!manager.areNotificationsEnabled()) {
                    last = null
                    delay(5000)
                    continue
                }
                var interval = 5000L
                val state = try {
                    val base = URL(BridgeJni.managementUrl())
                    require(base.host == "127.0.0.1" && base.ref?.startsWith("token=") == true)
                    val rows = snapshot(base, "/api/transfers").getJSONArray("transfers")
                    val jobs = (0 until rows.length()).map { rows.getJSONObject(it) }
                    val active = jobs.filter { it.optString("state") in setOf("sending","receiving","cancelling","local_authorized") }
                    val pending = snapshot(base, "/api/consents").getJSONArray("pending").length()
                    when {
                        pending > 0 -> "有 ${pending} 筆收件等待同意" to null
                        active.isNotEmpty() -> {
                            interval = 1000L
                            val size = active.sumOf { it.optDouble("size", 0.0) }
                            val bytes = active.sumOf { it.optDouble("bytes", 0.0) }
                            "傳輸中 · ${active.size} 筆" to if (size > 0) (100 * bytes / size).toInt().coerceIn(0, 100) else null
                        }
                        else -> {
                            val incoming = jobs.lastOrNull { it.optString("direction") == "incoming" }
                            val detail = when (incoming?.optString("state")) {
                                "completed" -> "最近收件已完成"
                                "partial" -> "最近收件部分完成"
                                "cancelled" -> "最近收件已取消"
                                "failed" -> "最近收件失敗"
                                else -> "等待傳輸"
                            }
                            detail to null
                        }
                    }
                } catch (e: Exception) {
                    if (!isActive) break
                    "無法讀取傳輸狀態" to null
                }
                if (isActive && manager.areNotificationsEnabled()) {
                    if (last != state) {
                        try {
                            manager.notify(1, notice(state.first, state.second))
                            last = state
                        } catch (e: SecurityException) {
                            // Permission can be revoked between the framework check and notify.
                            if (manager.areNotificationsEnabled()) throw e
                            last = null
                        }
                    }
                } else last = null
                delay(interval)
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_NOT_STICKY
    override fun onBind(intent: Intent?): IBinder? = null
    override fun onTimeout(startId: Int, fgsType: Int) {
        observer.cancel()
        stopSelf()
    }
    override fun onDestroy() {
        observer.cancel()
        stopForeground(STOP_FOREGROUND_REMOVE)
        BridgeJni.stopDaemon()
        super.onDestroy()
    }
}
