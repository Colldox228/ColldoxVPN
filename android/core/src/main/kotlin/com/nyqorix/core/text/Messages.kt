package com.nyqorix.core.text

import com.nyqorix.core.netadapt.FailureKind
import com.nyqorix.core.netadapt.Verdict

/**
 * User-facing explanations (Russian). Kept in :core so the wording is unit
 * tested and identical to the Linux client (`nyqorix-client probe`).
 */
object Messages {
    /** What to do when the subscription is not active (docs/PORTAL_DESIGN.md §2.3). */
    const val SUBSCRIPTION_HINT =
        "Продлите подписку в Telegram-боте @Nyqorix_vpn или в личном кабинете и подключитесь снова — профиль менять не нужно."

    fun verdict(v: Verdict): String = when (v) {
        Verdict.OK -> "Все разрешённые способы подключения работают."
        Verdict.NO_NETWORK -> "Нет подключения к интернету на этом устройстве. Проверьте Wi-Fi или мобильные данные."
        Verdict.DNS_FAILURE -> "Не удаётся определить адрес сервера (ошибка DNS). Попробуйте другую сеть или укажите сервер по IP."
        Verdict.PARTIALLY_BLOCKED -> "Часть способов подключения в этой сети недоступна. Можно использовать рекомендованный вариант."
        Verdict.UDP_BLOCKED -> "Эта сеть, похоже, блокирует UDP. Работает только подключение через TCP (NQX/TLS)."
        Verdict.HANDSHAKE_INTERRUPTED -> "Соединения обрываются на этапе установления. Вероятно, сеть фильтрует такие подключения."
        Verdict.SERVER_UNREACHABLE -> "Интернет работает, но сервер не отвечает ни по одному способу. Сервер выключен или недоступен из этой сети."
        Verdict.POLICY_RESTRICTED -> "Разрешённые администратором способы подключения в этой сети не работают. Обратитесь к администратору VPN."
        Verdict.SERVER_BUSY -> "Сервер перегружен или перезапускается. Подключение будет повторено позже."
        Verdict.SERVER_IDENTITY_MISMATCH -> "Сервер предъявил другой ключ, чем указан в профиле. Подключение остановлено: возможен перехват или устаревший профиль."
        Verdict.ACCESS_REVOKED -> "Доступ этого устройства отозван администратором."
        Verdict.SUBSCRIPTION_INACTIVE -> "Подписка не активна. $SUBSCRIPTION_HINT"
        Verdict.NOT_REGISTERED -> "Сервер не знает это устройство. Возможно, профиль ещё не применён на сервере или удалён."
        Verdict.INCOMPATIBLE -> "Версии приложения и сервера несовместимы. Обновите приложение или сервер."
    }

    /** Short reason for a failed connection attempt, plus what the user can do. */
    fun failure(k: FailureKind): Pair<String, String> = when (k) {
        FailureKind.TIMEOUT -> "Сервер не отвечает" to "Проверьте интернет. Если он работает — сеть может блокировать этот способ подключения; запустите диагностику."
        FailureKind.NETWORK_UNREACHABLE -> "Нет сети" to "Подключитесь к Wi-Fi или включите мобильные данные."
        FailureKind.DNS_FAILURE -> "Ошибка DNS" to "Не удалось найти адрес сервера. Попробуйте другую сеть."
        FailureKind.REFUSED -> "Соединение отклонено" to "Сервер или сеть отклонили подключение. Попробуйте позже или другой сервер."
        FailureKind.INTERRUPTED -> "Соединение прервано при установке" to "Сеть может фильтровать VPN. Запустите диагностику, чтобы найти рабочий вариант."
        FailureKind.PATH_MTU -> "Сеть не пропускает большие пакеты" to "Этот способ подключения не подходит для сети; приложение попробует другой."
        FailureKind.RESET -> "Сервер сбросил соединение" to "Обычно это перезапуск сервера. Подключение восстановится автоматически."
        FailureKind.IDLE_TIMEOUT -> "Связь с сервером потеряна" to "Восстанавливаем подключение…"
        FailureKind.RATE_LIMITED -> "Слишком много попыток" to "Сервер попросил подождать. Повтор будет выполнен автоматически."
        FailureKind.SERVER_FULL -> "Сервер перегружен" to "Попробуйте другой сервер или подождите."
        FailureKind.SERVER_SHUTDOWN -> "Сервер перезапускается" to "Подключение восстановится автоматически через несколько секунд."
        FailureKind.SESSION_EXPIRED -> "Плановое обновление сессии" to "Переподключаемся с новыми ключами…"
        FailureKind.INTERNAL_ERROR -> "Ошибка на сервере" to "Повторим попытку позже."
        FailureKind.PIN_MISMATCH -> "Подлинность сервера не подтверждена" to "Ключ сервера не совпадает с профилем. Не подключайтесь и получите новый профиль у администратора."
        FailureKind.AUTH_FAILED -> "Устройство не зарегистрировано" to "Попросите администратора выдать профиль заново."
        FailureKind.REVOKED -> "Доступ отозван" to "Администратор отозвал доступ этого устройства."
        FailureKind.SUBSCRIPTION_INACTIVE -> "Подписка не активна" to SUBSCRIPTION_HINT
        FailureKind.INCOMPATIBLE -> "Несовместимые версии" to "Обновите приложение (или попросите администратора обновить сервер)."
        FailureKind.PROTOCOL_ERROR -> "Ошибка протокола" to "Повторим попытку. Если повторяется — сообщите администратору и приложите журнал."
        FailureKind.PROVISIONING -> "Профиль ещё применяется на сервере" to "Он только что выдан — подождите несколько секунд, подключение повторится автоматически."
        FailureKind.REPLACED -> "Профиль используется на другом устройстве" to "Один профиль — одно устройство. Попросите отдельный профиль для каждого устройства."
        FailureKind.POLICY_DENIED -> "Способ подключения запрещён" to "Администратор не разрешил этот способ подключения для вашего профиля."
        FailureKind.LOCAL_ERROR -> "Ошибка на устройстве" to "Перезапустите приложение. Если повторяется — переустановите профиль."
    }
}
