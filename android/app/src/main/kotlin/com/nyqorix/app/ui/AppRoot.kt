package com.nyqorix.app.ui

import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation.NavGraph.Companion.findStartDestination
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import com.nyqorix.app.BuildConfig
import com.nyqorix.app.ui.screens.DiagnosticsScreen
import com.nyqorix.app.ui.screens.HomeScreen
import com.nyqorix.app.ui.screens.ImportScreen
import com.nyqorix.app.ui.screens.LogScreen
import com.nyqorix.app.ui.screens.ServersScreen
import com.nyqorix.app.ui.screens.SettingsScreen
import com.nyqorix.app.ui.theme.NyqorixColors
import com.nyqorix.app.vpn.TunnelState
import com.nyqorix.core.profile.Profile
import com.nyqorix.core.profile.ProfileException

private enum class Tab(val route: String, val title: String, val icon: ImageVector) {
    HOME("home", "Главная", Icons.Filled.Home),
    SERVERS("servers", "Серверы", Icons.AutoMirrored.Filled.List),
    DIAGNOSTICS("diagnostics", "Диагностика", Icons.Filled.Search),
    SETTINGS("settings", "Настройки", Icons.Filled.Settings),
}

private const val IMPORT = "import"
private const val LOG = "log"

/** Actions that need the Activity (VPN permission, system settings, links to the bot and cabinet). */
class PlatformActions(
    val connect: () -> Unit,
    val runDiagnostics: () -> Unit,
    val openSystemVpnSettings: () -> Unit,
    val openUrl: (String) -> Unit,
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppRoot(vm: AppViewModel, platform: PlatformActions) {
    val nav = rememberNavController()
    val backStack by nav.currentBackStackEntryAsState()
    val route = backStack?.destination?.route ?: Tab.HOME.route

    val state by vm.state.collectAsStateWithLifecycle()
    val traffic by vm.traffic.collectAsStateWithLifecycle()
    val profile by vm.profile.collectAsStateWithLifecycle()
    val settings by vm.settings.collectAsStateWithLifecycle()
    val online by vm.networkAvailable.collectAsStateWithLifecycle()
    val diag by vm.diag.collectAsStateWithLifecycle()
    val speed by vm.speed.collectAsStateWithLifecycle()
    val pendingImport by vm.pendingImport.collectAsStateWithLifecycle()
    val message by vm.message.collectAsStateWithLifecycle()
    val snackbar = remember { SnackbarHostState() }

    LaunchedEffect(message) {
        message?.let {
            snackbar.showSnackbar(it)
            vm.messageShown()
        }
    }

    pendingImport?.let { link -> ImportDialog(link, hasProfile = profile != null, vm = vm) }

    fun go(r: String) = nav.navigate(r) { launchSingleTop = true }
    fun goTab(r: String) = nav.navigate(r) {
        popUpTo(nav.graph.findStartDestination().id) { saveState = true }
        launchSingleTop = true
        restoreState = true
    }

    val isTab = Tab.entries.any { it.route == route }
    Scaffold(
        containerColor = MaterialTheme.colorScheme.background,
        snackbarHost = { SnackbarHost(snackbar) },
        topBar = {
            CenterAlignedTopAppBar(
                title = {
                    Text(
                        when (route) {
                            IMPORT -> "Добавить профиль"
                            LOG -> "Журнал"
                            Tab.HOME.route -> BuildConfig.PRODUCT_NAME
                            else -> Tab.entries.firstOrNull { it.route == route }?.title ?: ""
                        },
                    )
                },
                navigationIcon = {
                    if (!isTab) {
                        IconButton(onClick = { nav.popBackStack() }) {
                            Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Назад")
                        }
                    }
                },
                colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = {
            if (isTab) {
                NavigationBar(containerColor = MaterialTheme.colorScheme.surface) {
                    Tab.entries.forEach { tab ->
                        NavigationBarItem(
                            selected = route == tab.route,
                            onClick = { goTab(tab.route) },
                            icon = { Icon(tab.icon, contentDescription = null) },
                            label = { Text(tab.title) },
                            colors = NavigationBarItemDefaults.colors(
                                selectedIconColor = NyqorixColors.Primary,
                                selectedTextColor = NyqorixColors.Primary,
                                indicatorColor = NyqorixColors.Primary.copy(alpha = 0.15f),
                            ),
                        )
                    }
                }
            }
        },
    ) { padding ->
        NavHost(nav, startDestination = Tab.HOME.route, modifier = Modifier.padding(padding)) {
            composable(Tab.HOME.route) {
                val connected = state as? TunnelState.Connected
                val gateway = connected?.takeIf { it.transport == "wireguard" }?.let { vm.gatewayFor(it.serverId) }
                HomeScreen(
                    state = state,
                    traffic = traffic,
                    profile = profile,
                    settings = settings,
                    networkAvailable = online,
                    speed = speed,
                    onConnect = platform.connect,
                    onDisconnect = vm::disconnect,
                    onImport = { go(IMPORT) },
                    onServers = { goTab(Tab.SERVERS.route) },
                    onDiagnostics = { goTab(Tab.DIAGNOSTICS.route) },
                    onSpeedTest = gateway?.let { gw -> { vm.runSpeedTest(gw) } },
                    onOpenUrl = platform.openUrl,
                )
            }
            composable(Tab.SERVERS.route) {
                ServersScreen(
                    profile = profile,
                    settings = settings,
                    state = state,
                    onSelect = vm::selectServer,
                    onReconnect = vm::reconnect,
                    onImport = { go(IMPORT) },
                )
            }
            composable(Tab.DIAGNOSTICS.route) {
                DiagnosticsScreen(
                    diag = diag,
                    state = state,
                    profile = profile,
                    onRun = platform.runDiagnostics,
                    onApply = vm::applyRecommendation,
                    onConnect = {
                        platform.connect()
                        goTab(Tab.HOME.route)
                    },
                    onOpenLog = { go(LOG) },
                    onOpenUrl = platform.openUrl,
                )
            }
            composable(Tab.SETTINGS.route) {
                SettingsScreen(
                    settings = settings,
                    profile = profile,
                    backendAvailable = vm::backendAvailable,
                    onUpdate = vm::updateSettings,
                    onOpenSystemVpnSettings = platform.openSystemVpnSettings,
                    onImport = { go(IMPORT) },
                    onDeleteProfile = vm::deleteProfile,
                    onOpenLog = { go(LOG) },
                    onOpenUrl = platform.openUrl,
                )
            }
            composable(IMPORT) {
                ImportScreen(
                    hasProfile = profile != null,
                    onImport = vm::importProfile,
                    onDone = { goTab(Tab.HOME.route) },
                )
            }
            composable(LOG) {
                val lines by vm.logLines.collectAsStateWithLifecycle()
                LogScreen(lines, onClear = vm::clearLog)
            }
        }
    }
}

/** Confirmation for a profile link opened from another app (deep link). */
@Composable
private fun ImportDialog(link: String, hasProfile: Boolean, vm: AppViewModel) {
    val parsed = remember(link) {
        try {
            Result.success(Profile.parse(link))
        } catch (e: ProfileException) {
            Result.failure(e)
        }
    }
    val p = parsed.getOrNull()
    AlertDialog(
        onDismissRequest = vm::dismissImport,
        title = { Text(if (p != null) "Добавить профиль?" else "Профиль не принят") },
        text = {
            Text(
                if (p != null) {
                    "Поставщик: ${p.provider}\nУстройство: ${p.deviceName}\nСерверов: ${p.servers.size}" +
                        if (hasProfile) "\n\nТекущий профиль будет заменён." else ""
                } else {
                    parsed.exceptionOrNull()?.message ?: "неверная ссылка"
                },
            )
        },
        confirmButton = {
            if (p != null) {
                TextButton(onClick = {
                    when (val r = vm.importProfile(link)) {
                        is ImportResult.Ok -> vm.notify(if (r.replaced) "Профиль заменён" else "Профиль добавлен")
                        is ImportResult.Invalid -> vm.notify("Профиль не принят: ${r.reason}")
                    }
                }) { Text("Добавить") }
            } else {
                TextButton(onClick = vm::dismissImport) { Text("Закрыть") }
            }
        },
        dismissButton = {
            if (p != null) TextButton(onClick = vm::dismissImport) { Text("Отмена") }
        },
    )
}
