// Service « Ploc veille sur tes messages » : quand l'appli est fermée ou en arrière-plan, il garde une
// connexion « veilleur » au serveur Ploc (aucun service Google). Le serveur n'y envoie que « untel t'a
// écrit », jamais le contenu : les messages restent chiffrés et en attente jusqu'à l'ouverture de Ploc.
package org.papote.client

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject
import java.io.File
import java.util.concurrent.TimeUnit

class PlocWatchService : Service() {
  companion object {
    private const val CH_SERVICE = "ploc_veille"
    private const val CH_MESSAGES = "ploc_messages"
    private const val ONGOING_ID = 1
    /** Messages non lus par contact, depuis la dernière ouverture de l'appli */
    val unread = HashMap<String, Int>()

    /** Écrit par l'appli à la connexion (serveur + session), effacé à la déconnexion */
    fun watchFile(ctx: Context): File? =
      listOf(ctx.dataDir, ctx.filesDir).map { File(it, "watch.json") }.firstOrNull { it.isFile }

    fun start(ctx: Context) {
      if (watchFile(ctx) == null) return
      try { ContextCompat.startForegroundService(ctx, Intent(ctx, PlocWatchService::class.java)) } catch (_: Exception) {}
    }

    /** L'appli est ouverte : on efface les notifications de messages */
    fun clearMessages(ctx: Context) {
      val nm = NotificationManagerCompat.from(ctx)
      for (from in unread.keys) nm.cancel(notifId(from))
      unread.clear()
    }

    private fun notifId(from: String) = 1000 + (from.hashCode() and 0xffff)
  }

  private val client = OkHttpClient.Builder()
    .pingInterval(60, TimeUnit.SECONDS)   // garde la connexion ouverte à travers box et opérateurs
    .readTimeout(0, TimeUnit.MILLISECONDS)
    .build()
  private val main = Handler(Looper.getMainLooper())
  private var ws: WebSocket? = null
  private var retry = 0
  private var stopping = false

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    val nm = getSystemService(NotificationManager::class.java)
    nm.createNotificationChannel(NotificationChannel(CH_SERVICE, "Ploc reste connecté", NotificationManager.IMPORTANCE_MIN).apply {
      description = "Notification discrète, nécessaire pour être prévenu des messages quand Ploc est fermé"
      setShowBadge(false)
    })
    nm.createNotificationChannel(NotificationChannel(CH_MESSAGES, "Messages", NotificationManager.IMPORTANCE_HIGH).apply {
      description = "Nouveaux messages de tes contacts"
    })
    val ongoing = NotificationCompat.Builder(this, CH_SERVICE)
      .setSmallIcon(R.drawable.ic_stat_ploc)
      .setContentTitle("Ploc veille sur tes messages")
      .setContentText("Touche pour ouvrir Ploc")
      .setContentIntent(openApp())
      .setOngoing(true)
      .setPriority(NotificationCompat.PRIORITY_MIN)
      .build()
    val type = if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING else 0
    ServiceCompat.startForeground(this, ONGOING_ID, ongoing, type)
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (ws == null) connect()
    return START_STICKY
  }

  override fun onDestroy() {
    stopping = true
    main.removeCallbacksAndMessages(null)
    ws?.close(1000, null)
    super.onDestroy()
  }

  private fun openApp(): PendingIntent {
    val i = Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    return PendingIntent.getActivity(this, 0, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
  }

  private fun connect() {
    val f = watchFile(this) ?: return stopNow()
    val (server, token) = try {
      val j = JSONObject(f.readText()); j.getString("server") to j.getString("token")
    } catch (_: Exception) { return stopNow() }
    if (!server.startsWith("https://") && !server.startsWith("http://127.0.0.1") && !server.startsWith("http://localhost")) return stopNow()
    val url = server.trimEnd('/').replaceFirst("http", "ws") + "/ws"
    ws = client.newWebSocket(Request.Builder().url(url).build(), object : WebSocketListener() {
      override fun onOpen(webSocket: WebSocket, response: Response) {
        webSocket.send(JSONObject().put("type", "auth").put("token", token).put("watch", true).toString())
      }
      override fun onMessage(webSocket: WebSocket, text: String) {
        val v = try { JSONObject(text) } catch (_: Exception) { return }
        when (v.optString("type")) {
          "ready" -> retry = 0
          "wake" -> main.post { notifyMessage(v.optString("from"), v.optString("name")) }
          // session expirée ou révoquée : on s'arrête (l'appli redemandera la connexion)
          "error" -> if (v.optString("error") == "auth") main.post { f.delete(); stopNow() }
        }
      }
      override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = main.post { reconnectLater(webSocket) }.let {}
      override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = main.post { reconnectLater(webSocket) }.let {}
    })
  }

  private fun reconnectLater(dead: WebSocket) {
    if (ws !== dead || stopping) return
    ws = null
    val wait = minOf(300_000L, 2_000L shl minOf(retry++, 7))
    main.postDelayed({ if (ws == null && !stopping) connect() }, wait)
  }

  private fun stopNow() {
    stopping = true
    ws?.close(1000, null); ws = null
    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    stopSelf()
  }

  private fun notifyMessage(from: String, name: String) {
    if (from.isEmpty()) return
    val n = (unread[from] ?: 0) + 1
    unread[from] = n
    val who = name.ifBlank { from }.take(60)
    val notif = NotificationCompat.Builder(this, CH_MESSAGES)
      .setSmallIcon(R.drawable.ic_stat_ploc)
      .setColor(0xFFFF8A00.toInt())
      .setContentTitle(who)
      .setContentText(if (n == 1) "Nouveau message" else "$n nouveaux messages")
      .setContentIntent(openApp())
      .setAutoCancel(true)
      .setCategory(NotificationCompat.CATEGORY_MESSAGE)
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      // écran verrouillé : seulement « Ploc », ni le nom ni le nombre
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setPublicVersion(NotificationCompat.Builder(this, CH_MESSAGES).setSmallIcon(R.drawable.ic_stat_ploc)
        .setContentTitle("Ploc").setContentText("Nouveau message").build())
      .build()
    try { NotificationManagerCompat.from(this).notify(notifId(from), notif) } catch (_: SecurityException) {}
  }
}
