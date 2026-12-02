// Téléphone redémarré (ou Ploc mis à jour) : le service veilleur reprend, si un compte est connecté.
package org.papote.client

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class BootReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
      PlocWatchService.start(context)
    }
  }
}
