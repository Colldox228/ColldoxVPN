# Nyqorix Portal — проектирование (бот, сайт, личный кабинет, админка, оплата)

Статус: контракт для реализации. Идентификаторы, маршруты, таблицы и
callback-данные ниже — **обязательные**: разные части пишутся параллельно
и должны совпасть без догадок. Если что-то нужно изменить — изменяется
этот документ, а не только код.

Бренд: **Nyqorix VPN**, протокол **Nyqorix Transport (NQX)**, Telegram:
**Nyqorix Network (@Nyqorix_vpn)**. Язык интерфейса — русский.

## 1. Что это и где границы

`nyqorix-portal` — отдельная служба (Rust, axum, SQLite):

* Telegram-бот: баланс и пополнение, подписки, устройства, рефералы,
  скачивание приложения, вход в личный кабинет;
* сайт: публичная страница, страница загрузки приложения, **личный
  кабинет** (те же функции, что в боте), **админка** (вход через Telegram,
  управление всем: пользователи, балансы, подписки, устройства, серверы,
  мониторинг, тарифы, настройки, бот, рассылки, приложение, журнал аудита).

```
 Telegram ──(long polling или webhook)──┐
 Браузер ──HTTPS──► Caddy (443, TLS) ──► nyqorix-portal 127.0.0.1:8090 ──► SQLite portal.db
                                              │
                                              └─HTTP 127.0.0.1:7800 (токен "portal")──► nyqorix-control ──► узлы
 CryptoBot (опц.) ──HTTPS webhook──► Caddy ──► portal
```

Принципы:

* портал **не хранит закрытые ключи устройств и серверов**. Профиль
  (с ключами) приходит из control plane при выдаче/перевыпуске, сразу
  отдаётся пользователю и нигде не сохраняется;
* портал работает от отдельного пользователя `nyqorix-portal` без
  привилегий; секреты — файлы 0600 в `/etc/nyqorix/portal/`;
* к control plane портал обращается по loopback **отдельным токеном**
  (`portal_token_file` в control.toml) — его можно отозвать независимо от
  токена администратора, а журнал аудита control plane помечает действия
  как `portal`;
* деньги — только целые числа в минимальных единицах (копейки), тип
  `i64`. Никаких `f64` для денег;
* каждое изменение баланса — запись в журнале `ledger`; поле
  `users.balance_minor` — кеш суммы журнала, обновляется в той же
  транзакции (есть тест-инвариант);
* все операции оплаты идемпотентны (повторная доставка webhook или
  `successful_payment` не начисляет дважды);
* текст для пользователя — понятный и честный; ошибки — с кодом в
  журнале, без секретов.

## 2. Изменения в control plane / узле / протоколе (задача «C1»)

1. **Второй токен API.** `control.toml`: `portal_token_file =
   "/etc/nyqorix/portal.token"` (необязательный). Если задан, при
   `nyqorix-control init` создаётся (как admin.token, 256 бит, 0600), и
   middleware принимает его наравне с токеном администратора; в аудите
   актор `portal` (для админского — `admin`). Тот же механизм блокировки
   подбора. Портал читает тот же токен из своей копии
   `/etc/nyqorix/portal/control.token` (см. §11: каждая служба принимает
   только свой файл 0600).
2. **Устройства: владелец и приостановка.**
   * Поля устройства: `owner: Option<String>` (метка владельца, например
     `tg:123456789`, ≤ 64 символа, `[A-Za-z0-9:_-]`), `suspended: bool`,
     `suspend_reason: Option<String>` (≤ 200 символов).
   * Миграция схемы SQLite control plane → версия 3.
   * API: `POST /admin/v1/devices` тело `{"name": "...", "owner": "tg:1"}`
     (owner необязателен); `GET /admin/v1/devices?owner=tg:1` — фильтр;
     `POST /admin/v1/devices/{id}/suspend` тело `{"reason": "..."}` →
     204; `POST /admin/v1/devices/{id}/resume` → 204 (обе операции
     идемпотентны, для отозванных — 409); ответы `GET` содержат `owner`,
     `suspended`, `suspend_reason`.
   * `NodeDevice` получает `suspended: bool` (`#[serde(default)]`). Для
     приостановленного устройства control plane ставит и `revoked = true`,
     чтобы узлы старых версий отказывали (fail closed); новые узлы отдают
     приоритет `suspended`. `GET /admin/v1/status`: `devices_active` — не
     отозванные и не приостановленные, плюс поле `devices_suspended`.
     Узел: приостановленное устройство не получает доступа — пир
     WireGuard удаляется (как у отозванного), рукопожатие NQX отвергается
     кодом **`SUBSCRIPTION_INACTIVE`**, активные сессии закрываются этим
     кодом. Возобновление возвращает доступ без перевыпуска ключей.
   * `nyqctl device suspend <id> [--reason]`, `nyqctl device resume <id>`;
     `nyqctl device list` показывает владельца и приостановку.
3. **Код ошибки NQX `SUBSCRIPTION_INACTIVE`** — новый код (следующий
   свободный номер в `codes.rs`), класс повтора `Permanent`. Спецификация
   NQX_SPEC.md (раздел кодов ошибок) обновляется. netadapt (Rust и
   Kotlin): `FailureKind::SubscriptionInactive` / `SUBSCRIPTION_INACTIVE`,
   идентификатор `subscription_inactive` (и `SUBSCRIPTION_INACTIVE`),
   область `ACCOUNT`. Тексты (Kotlin `Messages`, Linux-клиент):
   «Подписка не активна» / «Продлите подписку в Telegram-боте
   @Nyqorix_vpn или в личном кабинете и подключитесь снова — профиль
   менять не нужно.» (Класс `Permanent`: наши клиенты сами не
   переподключаются, в приложении есть кнопка «Повторить»; официальные
   приложения WireGuard восстанавливают связь сами, как только узел
   вернёт пир.) Общие тест-векторы netadapt дополняются.
4. **Экспорт WireGuard-конфигурации** переносится из Linux-клиента в
   `nyqorix-common` (`profile::wireguard_config(&Profile, server_id) ->
   Result<String, ProfileError>`), Linux-клиент использует его. Портал тоже.
5. Тесты на всё перечисленное (store, http API, узел: приостановка →
   отказ с кодом → возобновление → доступ) и лабораторная проверка.

## 3. Крейты портала

Портал разбит на крейты, чтобы части собирались и тестировались
независимо (и разрабатывались параллельно):

| Каталог | Пакет | Что внутри |
|---|---|---|
| `portal/core` | `nyqorix-portal-core` (lib) | конфигурация, БД и миграции, деньги, предметная область (§6–7), клиент control plane, платежи (Stars, CryptoBot), клиент Telegram Bot API и его типы, QR (PNG/SVG), планировщик (`tick`), модуль `testing` (за cargo-feature `testing`: `MockTelegram` — axum-сервер, имитирующий Bot API и записывающий вызовы; `FakeControlPlane`; фабрики тестовых данных) |
| `portal/bot` | `nyqorix-portal-bot` (lib) | обработка апдейтов, экраны и клавиатуры §8, тексты, раннер polling, `fn webhook_router(state) -> axum::Router` для `POST /tg/webhook`, отправка outbox, рассылки, удаление сообщений с ключами |
| `portal/web` | `nyqorix-portal-web` (lib) | `fn router(state) -> axum::Router`: middleware (заголовки, сессии, CSRF, лимиты), вход (виджет, ссылки), публичные страницы, личный кабинет, админка, SVG-графики, webhook CryptoBot, шаблоны askama (`portal/web/templates`), статика (`portal/web/static`, вшита в бинарник) |
| `portal/server` | `nyqorix-portal` (bin `nyqorix-portal`) | CLI `run | init [--owner <tg_id>] | check-config | add-owner <tg_id> | login-link [--admin] <tg_id>` (последняя — одноразовая ссылка входа из консоли сервера); сборка: HTTP-сервер (web router + bot webhook router), задачи бота и планировщика (`scheduler::tick` каждые 30 с), корректное завершение по SIGTERM/SIGINT; `examples/mock_telegram.rs` — mock Bot API для теста развёртывания (в релиз не входит) |

Модули `portal/core/src`: `config.rs`, `db.rs`, `money.rs`, `control.rs`
(trait `ControlPlane` + `HttpControlPlane` + `FakeControlPlane` в
`testing`), `domain/{mod,users,plans,billing,devices,payments,referrals,
settings,outbox,audit,metrics,login}.rs`, `payments/{stars,cryptobot}.rs`,
`telegram/{mod,api,types}.rs`, `qr.rs`, `scheduler.rs`, `testing.rs`.

Зависимости (через workspace): axum, tokio, serde, serde_json, toml,
rusqlite (bundled), ring (HMAC/SHA-256, случайные числа), subtle, base64,
hex, uuid, tracing, anyhow/thiserror, qrcode (матрица) + `png` (PNG),
askama (шаблоны с автоэкранированием), HTTP-клиент с TLS на **rustls +
ring** (например hyper-util + hyper-rustls + webpki-roots, или reqwest с
rustls без aws-lc) — **`cargo deny check` обязан проходить** (OpenSSL и
aws-lc-sys запрещены политикой лицензий). `nyqorix-common` (профиль,
экспорт WireGuard). Внешних CDN, шрифтов и JS-библиотек нет.

## 4. Конфигурация `/etc/nyqorix/portal.toml`

```toml
listen = "127.0.0.1:8090"
# Публичный адрес сайта. Пусто — сайт доступен только локально
# (бот работает в режиме long polling, кнопка «Личный кабинет» скрыта).
public_url = "https://vpn.example.com"
database = "/var/lib/nyqorix-portal/portal.db"
data_dir = "/var/lib/nyqorix-portal"          # загрузки (APK)
trust_proxy = true                            # X-Forwarded-For только от 127.0.0.1
currency = "RUB"                              # символ ₽

[control]
url = "http://127.0.0.1:7800"
token_file = "/etc/nyqorix/portal/control.token"

[telegram]
token_file = "/etc/nyqorix/portal/bot.token"
mode = "polling"                              # polling | webhook (нужен public_url)
webhook_secret_file = "/etc/nyqorix/portal/webhook.secret"
api_base = "https://api.telegram.org"         # тесты подменяют
owners = [123456789]                          # владельцы (полные права в админке)
# username = "Nyqorix_vpn_bot"                # необязательно: имя бота, если getMe
#                                             # недоступен при старте (обычно из getMe)

[payments.stars]
enabled = true

[payments.cryptobot]
enabled = false
token_file = "/etc/nyqorix/portal/cryptobot.token"
api_base = "https://pay.crypt.bot/api"        # testnet: https://testnet-pay.crypt.bot/api
assets = ["USDT", "TON"]
```

Секреты читаются из файлов с проверкой прав (как у control plane:
доступ group/other запрещён). В журналы токены не попадают.

## 5. База данных (SQLite, `meta.schema_version` = 1)

```sql
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE users (
  id INTEGER PRIMARY KEY,
  tg_id INTEGER NOT NULL UNIQUE,
  username TEXT, first_name TEXT, last_name TEXT,
  created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
  referrer_id INTEGER REFERENCES users(id),
  ref_code TEXT NOT NULL UNIQUE,              -- 8 символов [a-z0-9]
  balance_minor INTEGER NOT NULL DEFAULT 0,
  blocked INTEGER NOT NULL DEFAULT 0, blocked_reason TEXT,
  is_admin INTEGER NOT NULL DEFAULT 0,        -- админ, назначенный владельцем
  bot_blocked INTEGER NOT NULL DEFAULT 0,     -- пользователь заблокировал бота
  trial_used INTEGER NOT NULL DEFAULT 0,
  welcome_bonus_paid INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE ledger (
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id),
  delta_minor INTEGER NOT NULL,
  kind TEXT NOT NULL,   -- topup|purchase|upgrade|refund|referral_bonus|welcome_bonus|admin_adjust
  ref TEXT,             -- id платежа / покупки
  note TEXT, actor TEXT NOT NULL,             -- system | user | admin:<tg_id>
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX ledger_once ON ledger(user_id, kind, ref)
  WHERE kind IN ('topup','referral_bonus','welcome_bonus','refund');
CREATE TABLE plans (
  id TEXT PRIMARY KEY,                        -- standard | premium | …
  name TEXT NOT NULL, devices INTEGER NOT NULL,
  active INTEGER NOT NULL DEFAULT 1, sort INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE plan_prices (
  plan_id TEXT NOT NULL REFERENCES plans(id), months INTEGER NOT NULL,
  price_minor INTEGER NOT NULL, PRIMARY KEY (plan_id, months)
);
CREATE TABLE subscriptions (
  user_id INTEGER PRIMARY KEY REFERENCES users(id),
  plan_id TEXT NOT NULL REFERENCES plans(id),
  expires_at INTEGER NOT NULL,
  auto_renew INTEGER NOT NULL DEFAULT 0,
  devices_suspended INTEGER NOT NULL DEFAULT 0,
  notified_3d INTEGER NOT NULL DEFAULT 0, notified_1d INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE purchases (
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, plan_id TEXT NOT NULL,
  months INTEGER NOT NULL, price_minor INTEGER NOT NULL,
  kind TEXT NOT NULL,   -- new|renew|upgrade|trial|admin_grant|auto_renew
  starts_at INTEGER NOT NULL, ends_at INTEGER NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE devices (
  id TEXT PRIMARY KEY,                        -- id устройства в control plane
  user_id INTEGER NOT NULL REFERENCES users(id),
  name TEXT NOT NULL,
  platform TEXT NOT NULL,                     -- nyqorix | wireguard
  created_at INTEGER NOT NULL, last_profile_at INTEGER NOT NULL
);
CREATE TABLE payments (
  id TEXT PRIMARY KEY,                        -- uuid, он же payload
  user_id INTEGER NOT NULL,
  provider TEXT NOT NULL,                     -- stars | cryptobot | manual
  amount_minor INTEGER NOT NULL,              -- сколько будет зачислено
  provider_amount TEXT NOT NULL,              -- «120 XTR», «2.10 USDT»…
  status TEXT NOT NULL,                       -- pending|paid|failed|expired|refunded
  provider_ref TEXT UNIQUE,                   -- telegram_payment_charge_id / invoice_id
  pay_url TEXT,
  created_at INTEGER NOT NULL, paid_at INTEGER, refunded_at INTEGER
);
CREATE TABLE login_tokens (
  token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL,
  purpose TEXT NOT NULL,                      -- lk | admin
  expires_at INTEGER NOT NULL, used_at INTEGER
);
CREATE TABLE sessions (
  id_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL,
  csrf TEXT NOT NULL, admin INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL, ip TEXT, user_agent TEXT
);
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);  -- JSON
CREATE TABLE outbox (
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL,
  kind TEXT NOT NULL, payload TEXT NOT NULL,  -- JSON
  created_at INTEGER NOT NULL, sent_at INTEGER, attempts INTEGER NOT NULL DEFAULT 0,
  error TEXT
);
CREATE TABLE scheduled_deletes (               -- сообщения с ключами в Telegram
  chat_id INTEGER NOT NULL, message_id INTEGER NOT NULL, delete_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, message_id)
);
CREATE TABLE broadcasts (
  id INTEGER PRIMARY KEY, text TEXT NOT NULL, created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL, status TEXT NOT NULL,   -- queued|sending|done|cancelled
  total INTEGER NOT NULL DEFAULT 0, sent INTEGER NOT NULL DEFAULT 0,
  failed INTEGER NOT NULL DEFAULT 0, cursor_user_id INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE audit (
  id INTEGER PRIMARY KEY, actor TEXT NOT NULL, action TEXT NOT NULL,
  target TEXT, details TEXT, created_at INTEGER NOT NULL
);
CREATE TABLE metrics_samples (
  ts INTEGER NOT NULL, server_id TEXT NOT NULL, online INTEGER NOT NULL,
  sessions INTEGER NOT NULL, rx_bytes INTEGER NOT NULL, tx_bytes INTEGER NOT NULL,
  PRIMARY KEY (ts, server_id)
);
CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);  -- offset бота, file_id APK и т. п.
```

Время — Unix-секунды (UTC). Отображение — в часовом поясе из настроек
(по умолчанию `Europe/Moscow`, смещение +3 ч; без зависимостей от tz-базы
допустимо хранить смещение в минутах).

## 6. Правила предметной области

### Тарифы (умолчания; всё меняется в админке)

| План | Устройств | 1 мес | 3 мес | 6 мес | 12 мес |
|---|---|---|---|---|---|
| `standard` «Стандарт» | 3 | 199 ₽ | 549 ₽ | 999 ₽ | 1 799 ₽ |
| `premium` «Премиум» | 5 | 299 ₽ | 799 ₽ | 1 499 ₽ | 2 699 ₽ |

Месяц = 30 суток.

### Подписка

* **Пробный период**: один раз на пользователя, план `standard`,
  `trial_days` суток (по умолчанию 3; 0 — выключено).
* **Покупка/продление** (`buy(plan, months)`): цена из `plan_prices`;
  баланс ≥ цены, иначе ошибка `InsufficientFunds { missing }`.
  * нет подписки или истекла → начало сейчас, тот же или любой план
    (если устройств больше лимита плана → ошибка `TooManyDevices`);
  * активна, тот же план → `expires_at += months·30 сут`;
  * активна, план выше (больше устройств) → это улучшение, см. ниже;
  * активна, план ниже → ошибка `DowngradeWhileActive` («сменить на
    более дешёвый тариф можно после окончания текущей подписки»).
* **Улучшение** (`upgrade(to_plan)`): только на план с бо́льшим
  количеством устройств, срок не меняется, цена
  `ceil((цена_1мес(новый) − цена_1мес(текущий)) · осталось_сек / (30·86400))`,
  округление вверх до рубля (до 100 минимальных единиц).
* **Автопродление** (флаг пользователя): в момент истечения, если баланс
  ≥ цены 1 месяца текущего плана → продление на 1 месяц (покупка
  `auto_renew`), уведомление.
* **Истечение**: `expires_at + grace_hours·3600 ≤ now` и автопродление не
  сработало → все устройства пользователя приостанавливаются в control
  plane (`reason = "subscription expired"`), `devices_suspended = 1`,
  уведомление. Любая успешная покупка/продление/улучшение/выдача
  администратором при `devices_suspended = 1` → возобновить все устройства.
* **Напоминания**: за ≤ 3 суток и за ≤ 1 сутки (по разу; флаги
  сбрасываются при продлении).

### Устройства

* Добавить можно при активной подписке (в т. ч. пробной) и если
  `count < plan.devices`. Платформа: `nyqorix` (приложение Nyqorix VPN,
  Android) или `wireguard` (официальное приложение WireGuard: iPhone,
  iPad, Windows, macOS, Linux, Android).
* Имя: 1–32 символа, без управляющих; по умолчанию «Устройство N».
* Профиль создаётся в control plane с `owner = "tg:<tg_id>"`, имя
  устройства в control plane: `"<tg_id>:<имя>"` (обрезать до лимита).
* **Профиль показывается один раз** (бот: QR + ссылка/файл, сообщение
  удаляется через `profile_message_ttl_min`, по умолчанию 15 мин; сайт:
  страница-ответ на POST с `Cache-Control: no-store`). Повторно —
  только «перевыпуск» (новые ключи, старый профиль перестаёт работать).
* Удаление = отзыв в control plane (`revoke`) + удаление строки портала.
* Заблокированный пользователь: все устройства приостановлены.

### Рефералы

* Ссылка: `https://t.me/<bot_username>?start=ref_<ref_code>`; сайт:
  `public_url/?ref=<ref_code>` (код запоминается в cookie на 30 дней и
  применяется при первом входе через виджет).
* Реферер назначается **только при создании пользователя**, нельзя самому
  себе, нельзя заблокированному.
* За каждое **оплаченное** пополнение реферала (провайдеры `stars`,
  `cryptobot`; не ручное начисление) реферер получает
  `floor(сумма · referral_percent / 100)` (по умолчанию 10 %), запись
  `referral_bonus` с `ref = payment_id` (идемпотентно).
* Приглашённый получает приветственный бонус `referral_welcome_bonus`
  (по умолчанию 50 ₽) при **первом** оплаченном пополнении (один раз).
* Статистика: приглашено, оплатили, заработано.

### Пополнение

* Суммы-кнопки: `topup_amounts` (по умолчанию 100, 300, 500, 1000 ₽) и
  «другая сумма» (от `topup_min` 50 ₽ до `topup_max` 50 000 ₽).
* **Telegram Stars** (валюта `XTR`): звёзд = `ceil(сумма_minor /
  stars_rate_minor)`, `stars_rate_minor` по умолчанию 150 (1 ⭐ = 1,50 ₽).
  Бот: `sendInvoice` (title «Пополнение баланса», description
  «Nyqorix VPN: +300 ₽ на баланс», payload = id платежа, currency XTR,
  prices `[{"label":"Пополнение","amount":<звёзды>}]`, provider_token
  пустой). Сайт: `createInvoiceLink` с тем же → редирект на ссылку.
  `pre_checkout_query`: платёж существует, `pending`, сумма/валюта
  совпадают, пользователь не заблокирован → `ok=true`, иначе `ok=false`
  с причиной. `successful_payment`: проверить payload, `XTR`,
  `total_amount`, затем `mark_paid(payment_id, telegram_payment_charge_id)`
  — идемпотентно, зачисление `topup` (ref = payment_id), бонусы,
  уведомление. Возврат (админ): `refundStarPayment` → статус
  `refunded`, списание `refund` (баланс может уйти в минус; это видно в
  админке).
* **CryptoBot** (если включён): `createInvoice` (`currency_type=fiat`,
  `fiat=<currency>`, `amount` в основных единицах «300.00»,
  `accepted_assets`, `payload` = id платежа, `expires_in` 3600) →
  `pay_url` (поле `bot_invoice_url`). Webhook `POST /pay/cryptobot` —
  проверка заголовка `crypto-pay-api-signature`:
  `hex(HMAC-SHA256(key = SHA-256(token), message = тело))`, сравнение за
  постоянное время; `update_type = invoice_paid` → `mark_paid(payload,
  invoice_id)`. Если webhook не настроен — планировщик раз в минуту
  опрашивает `getInvoices(invoice_ids=…)` для `pending` моложе 2 ч.
* **Ручное** пополнение (админ): `admin_adjust` (± с обязательной
  причиной), без реферальных бонусов.
* `/paysupport` и `/terms` в боте — тексты из настроек (требование
  Telegram для оплаты звёздами).

### Настройки (`settings`, JSON-значения; умолчания в коде)

`trial_days`=3, `grace_hours`=0, `referral_percent`=10,
`referral_welcome_bonus_minor`=5000, `stars_rate_minor`=150,
`topup_amounts_minor`=[10000,30000,50000,100000], `topup_min_minor`=5000,
`topup_max_minor`=5000000, `profile_message_ttl_min`=15,
`support_contact`="@Nyqorix_vpn", `welcome_text`, `help_text`,
`terms_text`, `paysupport_text`, `maintenance`=false,
`maintenance_text`, `registration_open`=true, `timezone_offset_min`=180,
`app_version`="", `app_changelog`="", `app_file`="" (имя файла в
`data_dir/downloads`), `app_sha256`="", `app_size`=0,
`app_external_url`="" (если APK лежит, например, в релизе GitHub),
`brand_name`="Nyqorix VPN", `brand_tg`="@Nyqorix_vpn".

## 7. Фасад предметной области (контракт для бота и сайта)

Все методы — `async fn …(&self, …) -> Result<T, PortalError>` у
`domain::Portal`. `PortalError` — enum с вариантами, у каждого метод
`user_message() -> String` (русский текст для пользователя):
`NotFound`, `Forbidden` (не админ / не владелец, неверная подпись webhook),
`Blocked`, `RegistrationClosed`, `InsufficientFunds { missing: Money }`,
`NoActiveSubscription`, `DeviceLimit { limit }`, `TooManyDevices { have, limit }`,
`DowngradeWhileActive`, `TrialUsed`, `TrialDisabled`, `InvalidInput(String)`,
`PaymentProviderUnavailable`, `Control(String)` (ошибка control plane),
`Internal(String)`.

```text
users:     upsert_tg_user(&TgUser, start_param: Option<&str>) -> (User, created: bool)
           user_by_tg(tg_id) / user_by_id(id) -> User
           is_admin(&User) -> bool            (owners из конфига или is_admin)
           set_blocked(admin, user_id, bool, reason) ; set_admin(owner, user_id, bool)
overview:  account_overview(user_id) -> AccountOverview { user, balance, subscription:
           Option<SubscriptionView{plan, plan_name, devices_limit, expires_at, days_left,
           active, auto_renew}>, devices: Vec<DeviceView>, trial_available: bool }
plans:     list_plans() -> Vec<PlanView{id,name,devices,prices:Vec<(months, Money)>,active}>
           quote_buy(user_id, plan, months) -> Quote{price, balance_after, kind}
           quote_upgrade(user_id, to_plan) -> Quote
billing:   start_trial(user_id) ; buy(user_id, plan, months) ; upgrade(user_id, to_plan)
           set_auto_renew(user_id, bool)
           admin_adjust_balance(admin, user_id, delta: Money, reason)
           admin_set_subscription(admin, user_id, plan, expires_at)   (выдать/изменить)
devices:   add_device(user_id, name, Platform) -> IssuedDevice{device: DeviceView,
           link: String (nyqorix://import/…), profile_json: String,
           wireguard_conf: Option<String>}       (ключи только в ответе!)
           reissue_device(user_id, device_id) -> IssuedDevice
           rename_device(user_id, device_id, name) ; delete_device(user_id, device_id)
           admin_delete_device / admin_suspend_device / admin_resume_device
payments:  create_topup(user_id, amount: Money, provider) -> Payment (pending; для stars
           содержит stars: i64; для cryptobot — pay_url)
           stars_precheck(payment_id, total_amount, currency, tg_id) -> Result<()>
           mark_paid(provider, payment_id, provider_ref, paid_amount_check) -> PaidOutcome
           {newly_paid: bool, payment, credited, balance,
            referrer_bonus: Option<(user_id, Money)>, welcome_bonus: Option<Money>}
           admin_refund(admin, payment_id) ; list_payments(filter)
referrals: referral_stats(user_id) -> ReferralStats{link_code, invited, paid, earned}
settings:  settings() -> Settings ; admin_update_settings(admin, patch)
           admin_update_plan(admin, PlanEdit)
login:     create_login_token(user_id, purpose) -> String (raw token, 32 байта base64url)
           consume_login_token(raw, purpose) -> User
sessions:  create_session(user_id, admin: bool, ip, ua) -> (raw_id, csrf)
           session(raw_id) -> Option<SessionInfo{user, csrf, admin}> ; destroy_session(raw_id)
outbox:    enqueue(user_id, Notification) ; next_batch(limit) ; mark_sent/failed
audit:     audit(actor, action, target, details) ; list_audit(page)
metrics:   sample(now) (из control plane) ; server_series(server_id, since) ;
           dashboard_stats() -> DashboardStats{users_total, users_new_7d, active_subs,
           trial_subs, revenue_30d, revenue_by_day: Vec<(day, Money)>, balances_total,
           online_sessions, servers_online, servers_total}
servers:   (прокси к control plane) list_servers, add_server -> node_token (один раз),
           set_server_enabled, rotate_server_token, remove_server, list_sessions
scheduler: scheduler::tick(&Portal, now) -> TickReport (свободная функция) —
           истечения, автопродления, напоминания (outbox), метрики, опрос
           CryptoBot, истечение неоплаченных счетов (Stars 24 ч, CryptoBot 2 ч),
           очистка
```

`Notification` (outbox `kind` + JSON): `payment_paid{amount, balance}`,
`referral_bonus{amount, from_name}`, `sub_expiring{days_left, expires_at}`,
`sub_expired`, `sub_renewed{plan, expires_at, auto}`, `devices_resumed`,
`admin_message{text}`, `refund{amount}`.

## 8. Telegram-бот

### Клиент Bot API (`telegram/api.rs`)

Методы: `getMe`, `getUpdates` (timeout 25, `allowed_updates =
["message","callback_query","pre_checkout_query","my_chat_member"]`),
`setWebhook`/`deleteWebhook`/`getWebhookInfo`, `sendMessage`,
`editMessageText`, `answerCallbackQuery`, `sendPhoto` (multipart, PNG),
`sendDocument` (multipart или `file_id`), `deleteMessage`, `sendInvoice`,
`createInvoiceLink`, `answerPreCheckoutQuery`, `refundStarPayment`,
`setMyCommands`. Ответ `{"ok":false,"error_code":429,
"parameters":{"retry_after":N}}` → повтор после паузы; 403 → пометить
`bot_blocked`. `parse_mode = "HTML"`, весь пользовательский ввод
экранируется (`&`, `<`, `>`). `api_base` из конфига (тесты поднимают
mock-сервер).

### Режимы

* `polling`: цикл `getUpdates` с сохранением `offset` в `kv`
  (`bot_offset`); при старте `deleteWebhook`.
* `webhook`: `setWebhook(url = public_url + "/tg/webhook",
  secret_token = webhook.secret, allowed_updates)`; маршрут
  `POST /tg/webhook` проверяет заголовок
  `X-Telegram-Bot-Api-Secret-Token` (за постоянное время).

### Экраны и данные кнопок (callback_data ≤ 64 байт)

Главное меню — одно сообщение, редактируется на месте:

```
🛡 Nyqorix VPN
Подписка: Стандарт · до 12.11.2026 (ещё 30 дн.)   | «нет активной подписки»
Баланс: 150 ₽ · Устройства: 2 из 3
[💳 Пополнить m:topup] [⭐ Подписка m:sub]
[📱 Устройства m:dev]   [🎁 Пригласить m:ref]
[⬇️ Приложение m:app]  [🌐 Личный кабинет — URL-кнопка]
[❓ Помощь m:help]
```

| Действие | callback_data |
|---|---|
| меню | `m:main`, `m:topup`, `m:sub`, `m:dev`, `m:ref`, `m:app`, `m:help` |
| пробный период | `trial` |
| выбор срока продления | `sub:buy:<plan>` → кнопки `sub:q:<plan>:<months>` |
| подтверждение покупки | `sub:ok:<plan>:<months>` |
| улучшение | `sub:upq:<plan>` → `sub:up:<plan>` |
| автопродление | `sub:auto:1` / `sub:auto:0` |
| пополнение: сумма | `tp:<amount_minor>`, «другая сумма» `tp:custom` (ждём число в следующем сообщении) |
| пополнение: способ | `tp:<amount_minor>:stars` / `tp:<amount_minor>:cb` |
| устройство | `dv:<device_id>`; `dv:add` → `dv:add:nyqorix` / `dv:add:wg`; `dv:re:<id>` (подтверждение `dv:re!:<id>`); `dv:rn:<id>` (ждём новое имя); `dv:del:<id>` (подтверждение `dv:del!:<id>`) |
| приложение: APK файлом (в разделе `m:app`, если APK лежит в `data_dir/downloads`; иначе там URL-кнопка на `app_external_url` или `/download`) | `app:apk` |
| назад | `m:main` (или раздел) |

Команды: `/start [ref_<code>|login|admin]`, `/menu`, `/balance`,
`/sub`, `/devices`, `/ref`, `/app`, `/cabinet`, `/help`, `/terms`,
`/paysupport`, `/admin` (только админам: URL-кнопка входа в админку).

Выдача профиля:

* `nyqorix`: `sendPhoto` QR (PNG) ссылки `nyqorix://import/…` с
  подписью-инструкцией; затем `sendDocument` файл
  `nyqorix-<имя>.nyqorix` (JSON профиля, приложение открывает его через
  «Добавить профиль → Файл»), в тексте — ссылка моноширинным шрифтом
  (нажатие копирует);
* `wireguard`: `sendPhoto` QR текста wg-quick конфигурации и
  `sendDocument` `nyqorix-<имя>.conf` (имя транслитерируется в латиницу и
  обрезается до 15 символов перед `.conf`: приложения WireGuard берут имя
  файла как имя туннеля/интерфейса, например `nyqorix-Telefon.conf`);
* оба сообщения ставятся в `scheduled_deletes` (удаление через TTL).
  Пользователь предупреждён.

Прочее: «Скачать приложение» — `sendDocument` APK (после первой отправки
сохранить `file_id` в `kv` и дальше слать по нему; если файла нет — ссылка
`app_external_url` или страница `/download`); режим обслуживания;
заблокированным — текст блокировки; лимит действий 30/мин на
пользователя; уведомления из outbox; рассылка — не быстрее 25 сообщений/с,
продолжение после перезапуска по `cursor_user_id`.

## 9. Сайт

Серверный рендеринг (askama), тёмная тема, адаптивная вёрстка, без внешних
ресурсов (кроме скрипта виджета `https://telegram.org/js/telegram-widget.js`
на странице входа). Палитра (как в приложении): фон `#0B0F1A`, поверхность
`#131A2A`, поверхность-2 `#1B2438`, линии `#2A3550`, основной `#3DDC97`,
вторичный `#5B8CFF`, предупреждение `#FFB547`, ошибка `#FF5C7A`, текст
`#E8ECF5`, второстепенный `#8A94AD`. Шрифт — системный стек.

### Маршруты

Публичные:

| Метод, путь | Назначение |
|---|---|
| GET `/` | главная: преимущества, тарифы из БД, кнопки «Telegram-бот», «Скачать», «Войти»; `?ref=` → cookie `nq_ref` |
| GET `/download` | версия, размер, SHA-256, инструкция, ссылки на WireGuard для других платформ |
| GET `/download/nyqorix.apk` | файл APK (`Content-Disposition: attachment`) или 302 на `app_external_url` |
| GET `/login` | виджет Telegram (если задан public_url и имя бота) + «Войти через бота» (`https://t.me/<bot>?start=login`); `?scope=admin` — вход в админку (виджет с `scope=admin`, кнопка `?start=admin`) |
| GET `/auth/telegram` | callback виджета (`id, first_name, last_name, username, photo_url, auth_date, hash`; подписаны только эти поля); `&scope=admin` → admin-сессия и `/admin` |
| GET `/auth/link?t=<token>` | вход по одноразовой ссылке из бота: страница с кнопкой «Войти» (токен не тратится — превью ссылок и предзагрузка его не расходуют) |
| POST `/auth/link` (поле `t`) | тратит токен (`lk` → кабинет, `admin` → admin-сессия и `/admin`); проверка `Origin` |
| POST `/logout` | выход |
| POST `/tg/webhook` | webhook Telegram (если режим webhook) |
| POST `/pay/cryptobot` | webhook CryptoBot |
| GET `/healthz` | `{"status":"ok"}` |
| GET `/static/*` | CSS/JS/изображения (вшиты в бинарник) |

Личный кабинет (сессия обязательна, иначе 303 на `/login`):

| Путь | Содержимое |
|---|---|
| GET `/cabinet` | баланс, подписка, устройства, быстрые действия |
| GET/POST `/cabinet/topup` | выбор суммы и способа → 303 на ссылку оплаты (Stars `createInvoiceLink` / CryptoBot `pay_url`) |
| GET `/cabinet/plans`, POST `/cabinet/plans/buy`, `/cabinet/plans/upgrade`, `/cabinet/plans/trial`, `/cabinet/plans/autorenew` | тарифы, покупка/продление/улучшение |
| GET `/cabinet/devices`, POST `/cabinet/devices/add`, `/cabinet/devices/{id}/reissue`, `/cabinet/devices/{id}/rename`, `/cabinet/devices/{id}/delete` | устройства; ответ на add/reissue — страница с профилем (SVG-QR, ссылка, кнопки «скачать .nyqorix/.conf» через `data:`-ссылки в той же странице), `Cache-Control: no-store` |
| GET `/cabinet/referral` | ссылка, статистика |
| GET `/cabinet/payments` | история пополнений и покупок |

Админка (сессия с `admin=1`; вход — тот же виджет/ссылка, но `admin`-сессия
живёт 12 ч и создаётся только для админов; все POST — аудит). Без сессии —
303 на `/login?scope=admin`; вошедший не-админ — 403; админ с обычной
сессией кабинета — 303 на вход в админку. Опасные действия (деньги,
блокировка, права, удаление устройства, возврат, выключение/удаление
сервера, новый токен узла, рассылка, завершение подписки) — в два шага:
POST без `confirm=1` показывает страницу подтверждения, действие — только
POST с `confirm=1`:

| Путь | Содержимое |
|---|---|
| GET `/admin` | KPI, графики (выручка 30 дн., сессии 24 ч), последние платежи, состояние серверов |
| GET `/admin/users?q=&page=` | поиск по tg id / username / имени |
| GET `/admin/users/{id}` + POST `…/balance`, `…/subscription`, `…/block`, `…/unblock`, `…/admin` (только владельцы), `…/devices/{dev}/suspend\|resume\|delete`, `…/message` | карточка пользователя и действия |
| GET `/admin/payments?status=&provider=&user=&page=`, POST `/admin/payments/{id}/refund` | платежи (фильтр и по пользователю), возврат звёзд |
| GET `/admin/servers`, POST `/admin/servers` (поля `id, name, host, country`, необязательный `control_url` — адрес API узлов главного сервера для команд; add → страница с токеном узла **один раз** и командами установки, `Cache-Control: no-store`), `/admin/servers/{id}/enable\|disable\|rotate-token\|remove` | серверы |
| GET `/admin/servers/{id}?range=24h\|7d` | мониторинг: онлайн, версия, аптайм, сессии, трафик, предупреждения, графики за 24 ч / 7 дн. Аптайм и доступность — по `metrics_samples` портала (control plane не отдаёт `uptime_s` узла); трафик — сумма положительных приращений счётчиков активных сессий |
| GET `/admin/sessions` | активные сессии (из control plane) |
| GET `/admin/plans`, POST `/admin/plans` | тарифы и цены |
| GET `/admin/settings`, POST `/admin/settings` | настройки §6 |
| GET `/admin/bot`, POST `/admin/bot/commands`, `/admin/bot/texts`, `/admin/bot/broadcast`, `/admin/bot/broadcast/{id}/cancel` | бот: getMe, режим, getWebhookInfo, тексты, команды, рассылки |
| GET `/admin/app`, POST `/admin/app` (multipart `csrf, version, changelog, apk`; поле `csrf` — до файла; ≤ 200 МиБ, сигнатура ZIP `PK\x03\x04`; файл `data_dir/downloads/nyqorix-vpn-<версия>.apk`), POST `/admin/app/link` (внешняя ссылка, версия, изменения; `drop_file=1` удаляет загруженный файл) | приложение: версия, файл, SHA-256, внешняя ссылка |
| GET `/admin/audit?page=` | аудит портала (и последние записи аудита control plane) |

### Безопасность веба

* Виджет: `data_check_string` = отсортированные `key=value` (без `hash`)
  через `\n`; `hash == hex(HMAC-SHA256(key = SHA-256(bot_token),
  data_check_string))` — сравнение за постоянное время; `auth_date` не
  старше 24 ч (для admin-сессии — 1 ч).
* Одноразовые ссылки: 32 случайных байта (ring `SystemRandom`), в БД —
  SHA-256, TTL 10 мин, одно использование.
* Сессии: cookie `nq_session` (32 байта, base64url), в БД — SHA-256;
  `HttpOnly; Path=/; SameSite=Lax`, `Secure` если `public_url` https;
  обычная — 30 сут, admin — 12 ч; новая сессия при каждом входе.
* CSRF: токен сессии в скрытом поле `csrf` каждой формы + проверка
  `Origin` (или `Referer`) = `public_url` для всех POST (кроме webhook'ов).
* Заголовки: `Content-Security-Policy: default-src 'self'; script-src
  'self' https://telegram.org; frame-src https://oauth.telegram.org;
  img-src 'self' data: https://t.me https://telegram.org; style-src 'self';
  object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action
  'self' https://t.me https://pay.crypt.bot`, `X-Content-Type-Options:
  nosniff`, `Referrer-Policy: same-origin`, `X-Frame-Options: DENY`.
  Инлайн-скриптов нет.
* Лимиты: вход/ссылки — 10/мин на IP; POST — 60/мин на сессию; webhooks —
  отдельный лимит. IP клиента — из `X-Forwarded-For` только если
  `trust_proxy` и соединение от 127.0.0.1.
* Проверка прав админа — экстрактор на каждом маршруте `/admin*`; все
  изменения — в аудит (актор `admin:<tg_id>`).
* Тело запроса: формы ≤ 64 КиБ, загрузка APK ≤ 200 МиБ (только `/admin/app`).

## 10. Мониторинг

Планировщик раз в минуту берёт `GET /admin/v1/servers` и
`GET /admin/v1/sessions` и пишет `metrics_samples` (онлайн = отчёт моложе
2 мин; сессии; суммарный трафик сессий). Хранение 30 суток. Графики —
SVG, рисуются на сервере (`web/charts.rs`): линия/область, подписи осей,
`<title>` для доступности, без JS.

## 11. Развёртывание

* Юнит `nyqorix-portal.service`: пользователь `nyqorix-portal`, без
  capabilities, `ProtectSystem=strict`, `ReadWritePaths=/var/lib/nyqorix-portal`,
  фильтр системных вызовов, `RestrictAddressFamilies=AF_INET AF_INET6
  AF_UNIX`, `PrivateUsers`, `PrivateIPC`, `ProtectProc=invisible`.
  Вместо `ReadOnlyPaths=/etc/nyqorix/portal /etc/nyqorix/portal.toml` —
  `TemporaryFileSystem=/etc/nyqorix:ro` + `BindReadOnlyPaths=/etc/nyqorix/portal.toml
  /etc/nyqorix/portal`: внутри службы `/etc/nyqorix` — пустая tmpfs только
  с файлами портала (токены control plane, ключи сервера, пароль копий для
  портала не существуют), а права `/etc/nyqorix` (0750 root:nyqorix) не
  нужно открывать пользователю портала. Оценка `systemd-analyze security`
  ≤ 2.5 проверяется тестом развёртывания. `ExecStartPre=… check-config`,
  `TimeoutStopSec=60` (у службы 15 с на часть при остановке).
* **Токен портала для control plane — два файла.** И `nyqorix-control`
  (пользователь `nyqorix`), и портал (`nyqorix-portal`) отказываются читать
  файл с секретом, у которого есть права group/other, поэтому один файл
  обеим службам не подходит. Один и тот же токен лежит в двух файлах 0600:
  `/etc/nyqorix/portal.token` (владелец `nyqorix`, `portal_token_file` в
  control.toml) и `/etc/nyqorix/portal/control.token` (владелец
  `nyqorix-portal`, `control.token_file` в portal.toml). `install.sh --portal`
  включает `portal_token_file` в control.toml, `nyqorix-control init`
  создаёт первый файл, установщик копирует его во второй (источник —
  копия control plane). `deploy/portal-token.sh check|sync|rotate`:
  проверка (оба есть, совпадают, 0600, нужные владельцы), копирование,
  смена токена в обоих файлах с перезапуском control plane и портала
  (портал на время смены остановлен, чтобы не предъявить старый токен и
  не попасть под блокировку подбора). `healthcheck.sh` сообщает о
  расхождении.
* `install.sh --portal --bot-token-file <файл> --owner <tg_id> [--domain
  vpn.example.com] [--cryptobot-token-file <файл>] [--bot-api-url URL]`
  (`--owner` повторяемый; при повторном запуске токен бота и владелец
  необязательны — берутся существующие):
  * без `--domain` — бот в режиме polling, сайт только на 127.0.0.1
    (админка через `ssh -L 8090:127.0.0.1:8090`); портов не открывает;
  * с `--domain` — после **отдельного подтверждения** ставит Caddy
    (пакет Ubuntu 24.04 `caddy`; на 22.04 — инструкция), пишет
    `/etc/caddy/Caddyfile` (reverse_proxy на 127.0.0.1:8090,
    `X-Forwarded-For {remote_host}`, HSTS, без access-лога — в адресах
    одноразовые ссылки входа; прежний Caddyfile сохраняется в
    `Caddyfile.before-nyqorix`, чужая конфигурация не меняется — тогда
    пишется `/etc/caddy/nyqorix-portal.caddy` для `import`), открывает
    80/443 (в ufw — только с `--configure-firewall`), режим бота webhook,
    создаёт `webhook.secret`. Напоминает настроить домен бота в
    @BotFather (`/setdomain`) для виджета входа;
  * `--cryptobot-token-file` включает `payments.cryptobot`;
  * `--bot-api-url` — свой сервер Bot API (по умолчанию
    `https://api.telegram.org`); тест развёртывания направляет так портал
    на mock Bot API;
  * в существующем `portal.toml` параметры меняют только свои ключи;
  * `nyqorix-portal init --owner …` (от root) создаёт базу (файл отдаётся
    пользователю портала) и регистрирует владельцев;
  * CLI для администратора: `nyqorix-portal login-link [--admin] <tg_id>`
    — одноразовая ссылка входа (админская — только владельцам и админам),
    `add-owner <tg_id>`, `check-config`.
* Резервная копия включает `portal.db` (онлайн-копия SQLite от имени
  `nyqorix-portal`, с проверкой целостности) и `/etc/nyqorix/portal*`;
  загруженный APK — нет. `restore.sh` возвращает базу и права файлов
  портала; healthcheck проверяет службу, `/healthz` портала, права
  секретов и совпадение токенов; `update.sh`/`rollback.sh` проверяют
  `portal.toml` новой версией и перезапускают портал (откат обновления,
  если портал не поднялся); `uninstall.sh` удаляет службу (данные — только
  с `--purge`) и возвращает прежний Caddyfile; `release.sh` собирает
  `nyqorix-portal`.
* Тест развёртывания проверяет установку с `--portal` (без домена) поверх
  установленного сервера: mock Bot API (`portal/server/examples/mock_telegram.rs`,
  статический бинарник) работает внутри контейнера, портал направлен на
  него через `--bot-api-url` — сеть и настоящий бот не нужны. Проверки:
  служба активна от `nyqorix-portal`, видит из `/etc/nyqorix` только свои
  файлы, оценка безопасности юнита ≤ 2.5, `/healthz` и главная на
  127.0.0.1:8090, наружу ничего не открыто, права секретов и две копии
  токена, бот отвечает на `/start`, вход владельца в админку по ссылке из
  `login-link --admin`, админка видит сервер через control plane,
  не-владельцу админская ссылка не выдаётся, а его сессия получает 403,
  повторная установка ничего не меняет, смена токена, healthcheck,
  `portal.db` в резервной копии и восстановление, перезапуск на новой
  версии при обновлении и после отката, удаление и `--purge`.

## 12. Тестирование (обязательно)

* Модульные: деньги и форматирование; цены/покупка/продление/улучшение
  (пропорция, округление), пробный период, автопродление, истечение и
  возобновление, лимиты устройств, рефералы (проценты, однократность,
  нельзя себе), идемпотентность `mark_paid`, инвариант баланса = сумма
  журнала, проверка подписи виджета (верный/неверный hash, просроченный
  auth_date), подпись CryptoBot, одноразовые токены, CSRF.
* Интеграционные: портал + **настоящий control plane** (in-process, как в
  `control-plane/tests/api.rs`) + **mock Telegram Bot API** (axum-сервер,
  записывает вызовы) — сценарии: `/start ref_…` → меню; пробный период;
  пополнение звёздами (`pre_checkout_query` → `successful_payment`,
  повтор доставки не начисляет дважды) → покупка → добавить устройство
  (в control plane появилось устройство с owner) → профиль отправлен
  (photo+document) и поставлен на удаление → истечение (планировщик) →
  устройства приостановлены в control plane → продление → возобновлены;
  админ-действия через HTTP (вход по токену, CSRF, не-админ получает 403).
* Лабораторный сценарий S21 (реальный узел): покупка → устройство
  подключается → истечение → узел отвергает с `SUBSCRIPTION_INACTIVE` →
  продление → подключение снова работает.
* Скриншоты страниц (Chromium headless) для проверки вёрстки.
* `cargo deny check`, clippy `-D warnings`, fmt.

## 13. Честные ограничения

* Реальные платежи (Stars, CryptoBot) проверяются только против
  mock-серверов; первую реальную оплату нужно провести вручную.
* Telegram требует, чтобы цифровые товары в ботах оплачивались звёздами;
  CryptoBot — внешний сервис со своими правилами.
* Законодательство о VPN, платежах и налогах различается по странам —
  ответственность оператора сервиса.
