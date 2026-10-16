package com.nyqorix.app.ui.components

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.nyqorix.app.BuildConfig
import com.nyqorix.core.account.AccountLinks

/** This build's bot and cabinet links (gradle properties nyqorix.botUsername, nyqorix.portalUrl). */
val accountLinks: AccountLinks = AccountLinks.of(BuildConfig.BOT_USERNAME, BuildConfig.PORTAL_URL)

/**
 * Subscription and balance live in the Telegram bot (and the web cabinet when
 * the build knows its address); the app only opens them.
 */
@Composable
fun AccountCard(intro: String, onOpenUrl: (String) -> Unit, modifier: Modifier = Modifier) {
    SectionCard(modifier, title = "Аккаунт") {
        Text(intro, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Button(
            onClick = { onOpenUrl(accountLinks.botUrl) },
            modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
        ) { Text("Купить или продлить подписку") }
        OutlinedButton(
            onClick = { onOpenUrl(accountLinks.botUrl) },
            modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
        ) { Text("Пополнить баланс") }
        accountLinks.cabinetUrl?.let { url ->
            OutlinedButton(
                onClick = { onOpenUrl(url) },
                modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
            ) { Text("Личный кабинет") }
        }
    }
}
