// Remplace la MainActivity générée par « tauri android init » (copiée par la CI, voir patch-android.py).
// - L'appli s'affiche bord à bord : on la décale sous la barre d'état (heure, batterie) et au-dessus de la
//   barre de navigation et du clavier, pour que rien ne soit caché.
// - Une fois un compte connecté : demande la permission des notifications et l'exemption d'optimisation
//   de batterie (une seule fois), et démarre le service veilleur qui prévient des messages appli fermée.
package org.papote.client

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.view.View
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // fond derrière la barre d'état : le bleu clair de l'en-tête Ploc, icônes foncées pour rester lisibles
    window.decorView.setBackgroundColor(0xFFDCE8FB.toInt())
    WindowCompat.getInsetsController(window, window.decorView).isAppearanceLightStatusBars = true
    WindowCompat.getInsetsController(window, window.decorView).isAppearanceLightNavigationBars = true
    val root = findViewById<View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
      val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime())
      v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }

  override fun onResume() {
    super.onResume()
    PlocWatchService.clearMessages(this)
    if (PlocWatchService.watchFile(this) != null) askOnce()
    else PlocWatchService.start(this)   // (arrête le veilleur : déconnecté, ou mode Économie)
  }

  override fun onPause() {
    super.onPause()
    // l'appli passe en arrière-plan : le veilleur prend le relais (démarré tant qu'on est encore visible)
    PlocWatchService.start(this)
  }

  /** Une seule fois : notifications, puis « ne pas restreindre la batterie » (sinon Android coupe le veilleur) */
  @SuppressLint("BatteryLife")
  private fun askOnce() {
    val prefs = getSharedPreferences("ploc", MODE_PRIVATE)
    if (Build.VERSION.SDK_INT >= 33 &&
      ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
      !prefs.getBoolean("asked_notif", false)) {
      prefs.edit().putBoolean("asked_notif", true).apply()
      ActivityCompat.requestPermissions(this, arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
      return
    }
    val pm = getSystemService(PowerManager::class.java)
    if (!pm.isIgnoringBatteryOptimizations(packageName) && !prefs.getBoolean("asked_battery", false)) {
      prefs.edit().putBoolean("asked_battery", true).apply()
      try {
        startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")))
      } catch (_: Exception) {}
    }
  }
}
