package com.nyqorix.app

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
import com.nyqorix.app.ui.AppRoot
import com.nyqorix.app.ui.AppViewModel
import com.nyqorix.app.ui.PlatformActions
import com.nyqorix.app.ui.theme.NyqorixTheme

class MainActivity : ComponentActivity() {
    private val vm: AppViewModel by viewModels()

    /** What to do once the user has granted the VPN permission. */
    private var afterConsent: (() -> Unit)? = null

    /** Android's own consent dialog for creating a VPN. */
    private val vpnConsent = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        val action = afterConsent
        afterConsent = null
        if (r.resultCode == RESULT_OK) action?.invoke() else vm.vpnPermissionDenied()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) handleIntent(intent)
        val actions = PlatformActions(
            connect = { withVpnConsent(vm::connect) },
            // WireGuard diagnostics bring up a short-lived VPN: needs the same permission.
            runDiagnostics = { withVpnConsent(vm::runDiagnostics) },
            openSystemVpnSettings = ::openVpnSettings,
        )
        setContent {
            NyqorixTheme {
                AppRoot(vm, actions)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    /** nyqorix://import/… links: shown for confirmation, never imported silently. */
    private fun handleIntent(intent: Intent?) {
        val data = intent?.data ?: return
        if (intent.action == Intent.ACTION_VIEW && data.scheme == "nyqorix" && data.host == "import") {
            vm.offerImport(data.toString())
        }
    }

    private fun withVpnConsent(action: () -> Unit) {
        val consent = VpnService.prepare(this)
        if (consent == null) {
            action()
        } else {
            afterConsent = action
            vpnConsent.launch(consent)
        }
    }

    private fun openVpnSettings() {
        try {
            startActivity(Intent(Settings.ACTION_VPN_SETTINGS))
        } catch (e: ActivityNotFoundException) {
            vm.notify("На этом устройстве нет экрана системных настроек VPN.")
        }
    }
}
