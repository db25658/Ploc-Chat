// Service « Ploc veille sur tes messages » : quand l'appli est fermée ou en arrière-plan, il garde une
// connexion « veilleur » au serveur Ploc (aucun service Google). Le serveur n'y envoie que « untel t'a
// écrit », jamais le contenu : les messages restent chiffrés et en attente jusqu'à l'ouverture de Ploc.
// Il vit dans son propre processus (android:process, voir patch-android.py) : fermer Ploc arrête tout le
// processus de l'appli, et Android prendrait ça pour un plantage du veilleur (relance retardée, jusqu'à
// plusieurs minutes). Conséquence : rien en mémoire n'est partagé avec MainActivity.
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

    /** Écrit par l'appli à la connexion (serveur + session), effacé à la déconnexion */
    fun watchFile(ctx: Context): File? =
      listOf(ctx.dataDir, ctx.filesDir).map { File(it, "watch.json") }.firstOrNull { it.isFile }

    /** Démarre le veilleur si un compte est connecté (et les notifications appli fermée activées), l'arrête sinon */
    fun start(ctx: Context) {
      val i = Intent(ctx, PlocWatchService::class.java)
      if (watchFile(ctx) == null) { ctx.stopService(i); return }
      try { ContextCompat.startForegroundService(ctx, i) } catch (_: Exception) {}
    }

    /** Intervalles de ping essayés : on allonge tant que la connexion tient, on raccourcit si elle tombe.
     *  Chaque ping réveille la radio quelques secondes : c'est le seul vrai coût en batterie. */
    private val PING_STEPS = longArrayOf(60_000, 180_000, 300_000, 600_000, 900_000)
    private const val PONG_WAIT = 30_000L
    /** Délai pour être connecté ET accepté par le serveur ; sinon on abandonne et on recommence */
    private const val OPEN_WAIT = 30_000L
    private const val OK_TO_GROW = 3

    /** L'appli est ouverte : on efface les notifications de messages */
    fun clearMessages(ctx: Context) {
      val nm = ctx.getSystemService(NotificationManager::class.java)
      for (n in nm.activeNotifications) if (n.notification.channelId == CH_MESSAGES) nm.cancel(n.tag, n.id)
    }

    private fun notifId(from: String) = 1000 + (from.hashCode() and 0xffff)
  }

  // Pas de ping automatique d'OkHttp : on les envoie nous-mêmes, à un rythme qui s'adapte au réseau
  private val client = OkHttpClient.Builder().readTimeout(0, TimeUnit.MILLISECONDS).build()
  private val main = Handler(Looper.getMainLooper())
  private var ws: WebSocket? = null
  /** Session utilisée par la connexion en cours */
  private var session: Pair<String, String>? = null
  private var retry = 0
  private var stopping = false
  private var ready = false
  private var okAtStep = 0
  // (pas le fichier « ploc » de MainActivity : deux processus s'y écraseraient)
  private val prefs by lazy { getSharedPreferences("ploc_veille", MODE_PRIVATE) }
  private var step: Int
    get() = prefs.getInt("ping_step", 0).coerceIn(0, PING_STEPS.size - 1)
    set(v) = prefs.edit().putInt("ping_step", v.coerceIn(0, PING_STEPS.size - 1)).apply()

  private val pingTask = Runnable {
    val s = ws ?: return@Runnable
    s.send("{\"type\":\"ping\"}")
    main.postDelayed(pongTimeout, PONG_WAIT)
  }
  /** Pas de réponse : la box ou l'opérateur a coupé la connexion en silence -> rythme plus court */
  private val pongTimeout = Runnable {
    step = step - 1
    okAtStep = 0
    ws?.cancel()
  }

  /** Connexion ouverte mais serveur muet : sans ce délai, le veilleur attendrait pour toujours */
  private val openTimeout = Runnable { ws?.cancel() }

  private fun schedulePing() {
    main.removeCallbacks(pingTask)
    main.postDelayed(pingTask, PING_STEPS[step])
  }

  private fun onPong() {
    main.removeCallbacks(pongTimeout)
    if (++okAtStep >= OK_TO_GROW && step < PING_STEPS.size - 1) { step = step + 1; okAtStep = 0 }
    schedulePing()
  }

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
    if (ws != null && readSession() != session) {   // autre compte ou autre serveur depuis
      val old = ws
      ws = null; ready = false; retry = 0
      main.removeCallbacksAndMessages(null)
      old?.close(1000, null)
    }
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

  private fun readSession(): Pair<String, String>? = try {
    watchFile(this)?.let { val j = JSONObject(it.readText()); j.getString("server") to j.getString("token") }
  } catch (_: Exception) { null }

  private fun connect() {
    val s = readSession() ?: return stopNow()
    val (server, token) = s
    session = s
    if (!server.startsWith("https://") && !server.startsWith("http://127.0.0.1") && !server.startsWith("http://localhost")) return stopNow()
    val url = server.trimEnd('/').replaceFirst("http", "ws") + "/ws"
    ws = client.newWebSocket(Request.Builder().url(url).build(), object : WebSocketListener() {
      override fun onOpen(webSocket: WebSocket, response: Response) {
        webSocket.send(JSONObject().put("type", "auth").put("token", token).put("watch", true).toString())
      }
      override fun onMessage(webSocket: WebSocket, text: String) {
        val v = try { JSONObject(text) } catch (_: Exception) { return }
        when (v.optString("type")) {
          "ready" -> main.post {
            if (ws !== webSocket) return@post
            main.removeCallbacks(openTimeout)
            retry = 0; ready = true; okAtStep = 0; schedulePing()
          }
          "pong" -> main.post { onPong() }
          "wake" -> main.post { notifyMessage(v.optString("from"), v.optString("name"), v.optInt("count", 0)) }
          // session expirée ou révoquée : on s'arrête (l'appli redemandera la connexion)
          // — sauf si l'appli s'est reconnectée entre-temps : le fichier contient alors une session neuve
          "error" -> if (v.optString("error") == "auth") main.post {
            if (ws === webSocket && readSession() == s) { watchFile(this@PlocWatchService)?.delete(); stopNow() }
          }
        }
      }
      // fermé par le serveur (mise à jour…) : sans cette réponse, OkHttp n'appelle jamais onClosed
      override fun onClosing(webSocket: WebSocket, code: Int, reason: String) { webSocket.close(1000, null) }
      override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = main.post { reconnectLater(webSocket) }.let {}
      override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = main.post { reconnectLater(webSocket) }.let {}
    })
    main.removeCallbacks(openTimeout)
    main.postDelayed(openTimeout, OPEN_WAIT)
  }

  private fun reconnectLater(dead: WebSocket) {
    if (ws !== dead || stopping) return
    main.removeCallbacks(pingTask); main.removeCallbacks(pongTimeout); main.removeCallbacks(openTimeout)
    // connexion établie puis tombée : le rythme était peut-être trop long pour ce réseau
    if (ready) { step = step - 1; okAtStep = 0 }
    ready = false
    ws = null
    val wait = minOf(300_000L, 2_000L shl minOf(retry++, 7))
    main.postDelayed({ if (ws == null && !stopping) connect() }, wait)
  }

  private fun stopNow() {
    stopping = true
    main.removeCallbacksAndMessages(null)
    ws?.close(1000, null); ws = null
    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    stopSelf()
  }

  /** count : nombre de messages de ce contact qui t'attendent (donné par le serveur) */
  private fun notifyMessage(from: String, name: String, count: Int) {
    if (from.isEmpty()) return
    val n = maxOf(count, 1)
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
