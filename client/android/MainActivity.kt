// Remplace la MainActivity générée par « tauri android init » (copiée par la CI).
// L'appli s'affiche bord à bord : on la décale sous la barre d'état (heure, batterie) et au-dessus de la
// barre de navigation et du clavier, pour que rien ne soit caché.
package org.papote.client

import android.os.Bundle
import android.view.View
import androidx.activity.enableEdgeToEdge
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
}
