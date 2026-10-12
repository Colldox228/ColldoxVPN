package org.aethervpn.app

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import org.aethervpn.app.ui.AppRoot
import org.aethervpn.app.ui.AppViewModel
import org.aethervpn.app.ui.PlatformActions
import org.aethervpn.app.ui.theme.AetherTheme

class MainActivity : ComponentActivity() {
    private val vm: AppViewModel by viewModels()

    /** Android's own consent dialog for creating a VPN. */
    private val vpnConsent = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        if (r.resultCode == RESULT_OK) vm.connect() else vm.vpnPermissionDenied()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) handleIntent(intent)
        val actions = PlatformActions(connect = ::connectWithConsent, openSystemVpnSettings = ::openVpnSettings)
        setContent {
            AetherTheme {
                AppRoot(vm, actions)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    /** aether://import/… links: shown for confirmation, never imported silently. */
    private fun handleIntent(intent: Intent?) {
        val data = intent?.data ?: return
        if (intent.action == Intent.ACTION_VIEW && data.scheme == "aether" && data.host == "import") {
            vm.offerImport(data.toString())
        }
    }

    private fun connectWithConsent() {
        val consent = VpnService.prepare(this)
        if (consent == null) vm.connect() else vpnConsent.launch(consent)
    }

    private fun openVpnSettings() {
        try {
            startActivity(Intent(Settings.ACTION_VPN_SETTINGS))
        } catch (e: ActivityNotFoundException) {
            vm.notify("На этом устройстве нет экрана системных настроек VPN.")
        }
    }
}
