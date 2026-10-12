# Журнал изменений

Формат — [Keep a Changelog](https://keepachangelog.com/ru/1.1.0/),
версии — [SemVer](https://semver.org/lang/ru/).

## [Не выпущено] — 0.1.0

Первая рабочая версия: сервер, панель управления, Linux-клиент,
Android-приложение, протокол NQX (экспериментальный).

### Изменено

* **Переименование: AetherVPN → Nyqorix VPN, протокол AVP → Nyqorix
  Transport (NQX), ALPN `nqx/1`, идентификаторы транспортов
  `nqx-quic`/`nqx-tls`, пути `/etc/nyqorix` и т. д.** Подробно:
  * продукт — **Nyqorix VPN**; Telegram — **Nyqorix Network**
    ([@Nyqorix_vpn](https://t.me/Nyqorix_vpn)); `provider` в новых
    профилях — `Nyqorix VPN`;
  * протокол — **Nyqorix Transport (NQX)**, спецификация
    [NQX_SPEC.md](NQX_SPEC.md) (бывший `AVP_SPEC.md`); ALPN `avp/1` →
    `nqx/1` (старый не принимается); транспорты `avp-quic`/`avp-tls` →
    `nqx-quic`/`nqx-tls`; поля профиля `avp_key_seed` и `avp` →
    `nqx_key_seed` и `nqx`, поле API узлов `avp_pin` → `nqx_pin`;
  * ссылка импорта профиля `aether://import/` → `nyqorix://import/`;
  * крейты и программы: `avp-proto`/`avp-transport` →
    `nqx-proto`/`nqx-transport`, `aether-common` → `nyqorix-common`,
    `aether-netadapt` → `nyqorix-netadapt`, `aether-node` →
    `nyqorix-node`, `aether-control` → `nyqorix-control`, `aetherctl` →
    `nyqctl`, `aether-client` → `nyqorix-client`, `aether-labnet` →
    `nyqorix-labnet`, `aether-android` → `nyqorix-android`
    (`libnyqorix_android.so`);
  * сервер: `/etc/aethervpn`, `/var/lib/aethervpn`, `/opt/aethervpn`,
    `/var/backups/aethervpn` → `/etc/nyqorix`, `/var/lib/nyqorix`,
    `/opt/nyqorix`, `/var/backups/nyqorix`; пользователь `nyqorix`;
    службы `nyqorix-node`, `nyqorix-control`, `nyqorix-backup`,
    `nyqorix-healthcheck`; секция `[avp]` в `node.toml` → `[nqx]`;
    интерфейс `avp0` → `nqx0`; таблица nftables `inet nyqorix`; метрики
    `aether_*`/`aether_avp_*` → `nyqorix_*`/`nyqorix_nqx_*`; архив релиза
    `nyqorix-<версия>-<arch>.tar.gz`; файл ключа узла `keys/avp.key` →
    `keys/nqx.key`, столбец базы `avp_pin` → `nqx_pin` (базы и каталоги
    ключей, созданные старыми программами, не подходят);
  * Linux-клиент: интерфейс по умолчанию `aether0` → `nyqorix0`, файлы
    профилей `*.aether` → `*.nyqorix`;
  * Android: `applicationId` `com.nyqorix.vpn`, пакеты `com.nyqorix.app`
    и `com.nyqorix.core`, название «Nyqorix VPN»; секреты подписи
    `NYQORIX_KEYSTORE_B64`, `NYQORIX_KEYSTORE_PASSWORD`,
    `NYQORIX_KEY_ALIAS`, `NYQORIX_KEY_PASSWORD`.

  Совместимости со старыми именами нет: развёрнутых установок не было.
  Результаты тестов и бенчмарков в `benchmarks/results/**` получены до
  переименования и остались под старыми именами.

### Добавлено

* **Протокол NQX, ревизия 1** ([NQX_SPEC.md](NQX_SPEC.md)): QUIC
  (датаграммы RFC 9221) и TLS 1.3/TCP; взаимная аутентификация с
  закреплённым ключом сервера; TLV-сообщения с критичными полями; коды
  ошибок с классами повтора; ECHO для измерения пути данных и проверки
  MTU; миграция соединения при смене сети; Retry без состояния, лимиты
  рукопожатий (с учётом CGNAT) и сессий; анти-спуфинг; ICMP «Packet Too Big».
* **Сервер `nyqorix-node`**: WireGuard (ядро или wireguard-go) и NQX на
  одном узле; отдельная таблица nftables (NAT, пересылка, MSS, изоляция
  клиентов); кеш состояния на диске — работа без control plane;
  внутритуннельные echo и тест скорости; метрики Prometheus и `/health`.
* **Control plane `nyqorix-control` + `nyqctl`**: устройства, серверы,
  выдача, перевыпуск и отзыв профилей (QR в терминале); раздельные API
  для администратора и узлов на loopback; токены с блокировкой подбора;
  журнал аудита; SQLite с миграциями схемы.
* **Network Adaptation** (общая логика Rust/Kotlin с общими
  тест-векторами): оценка транспортов, экспоненциальная задержка с
  разбросом и пределом попыток, переключение при потерях, диагностика
  сети с честными вердиктами (без обхода ограничений).
* **Linux-клиент `nyqorix-client`**: подключение через NQX, диагностика
  (`probe`), экспорт конфигурации WireGuard.
* **Android-приложение**: главный экран с графиком скорости, задержкой и
  потерями; серверы; импорт профиля (QR, ссылка, файл; ссылки из других
  приложений — только с подтверждением); диагностика; настройки
  (транспорт, экспериментальный NQX, автопереподключение, локальная сеть,
  системный kill switch); журнал без секретов. Профиль зашифрован ключом
  Android Keystore. NQX — через нативную библиотеку Rust (JNI).
* **Развёртывание**: идемпотентный установщик с планом и предупреждениями,
  службы systemd с минимальными правами, обновление с автооткатом,
  откат, зашифрованные резервные копии, проверка здоровья, удаление;
  статические релизы (musl).
* **Тесты и инструменты**: лабораторный стенд на сетевых пространствах и
  эмулятор сети `nyqorix-labnet`; сценарии S1–S20; тест развёртывания в
  контейнере с systemd; бенчмарки NQX против WireGuard с автоматическим
  отчётом; fuzzing; CI (fmt, clippy, тесты, cargo-deny, fuzz, лаборатория,
  развёртывание, APK); черновик релиза по тегу.

### Исправлено по результатам тестов

* NQX: загрузка падала с ~1 Гбит/с до 17 Мбит/с — обнаружение «чёрной
  дыры» MTU в QUIC срабатывало от потерь при перегрузке. MTU туннеля теперь
  считается от минимального MTU пути.
* NQX: при 1 % случайных потерь пропускная способность падала до ~3 Мбит/с
  с внешним контролем перегрузки CUBIC; по умолчанию теперь BBR
  (~86 Мбит/с в тех же условиях).
* Диагностика WireGuard ломала следующее подключение (26 с задержки из-за
  отметок времени TAI64N) — отдельный диагностический ключ.
* `AUTH_FAILED` сразу после выдачи профиля останавливал подключение —
  окно `provisioning` 180 с.
* Ограничение рукопожатий отвергало клиентов за одним CGNAT — лимиты
  увеличены и настраиваются.
* Узел не запускался на ядре без IPv6 (`[::]:8443`) — автоматический
  переход на `0.0.0.0`.
* Откат после неудачного обновления блокировался ограничением перезапусков
  systemd — сброс состояния перед перезапуском.
* Ошибки разбора профиля могли процитировать входные данные с ключами — теперь нет.
