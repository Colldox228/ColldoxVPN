# Nyqorix VPN

Собственный VPN: сервер для Linux VPS, Android-приложение, панель
управления устройствами и экспериментальный протокол **Nyqorix Transport
(NQX)**.

Telegram: **Nyqorix Network** — [@Nyqorix_vpn](https://t.me/Nyqorix_vpn).

* **Стабильная основа — WireGuard.** Проверенный протокол; сервер
  управляет им сам, приложение использует официальную библиотеку
  WireGuard для Android.
* **Экспериментальный протокол — Nyqorix Transport (NQX).** Работает
  поверх QUIC (UDP) или TLS 1.3 (TCP) и использует только стандартную
  криптографию. Спецификация — [NQX_SPEC.md](NQX_SPEC.md). По умолчанию
  выключен, включается администратором и пользователем явно.

> **Статус.** Система собрана и проверена автоматическими тестами,
> fuzzing-ом и лабораторными сценариями на одной машине (сетевые
> пространства Linux, эмулятор потерь и задержек). Установка проверена
> в контейнере Ubuntu 24.04 с systemd. **Не проверено:** реальный VPS,
> реальные Android-устройства, IPv6 в реальной сети оператора, батарея.
> Независимого аудита безопасности не было. Подробно — [docs/STATUS.md](docs/STATUS.md).

## С чего начать

* **Хочу свой VPN** → [docs/BEGINNER_GUIDE.md](docs/BEGINNER_GUIDE.md):
  пошагово от аренды сервера до первого подключения телефона.
* **Администратор** → [docs/OPERATIONS.md](docs/OPERATIONS.md):
  установка, обновление и откат, резервные копии, мониторинг.
* **Разработчик** → [ARCHITECTURE.md](ARCHITECTURE.md), [TESTING.md](TESTING.md).

## Компоненты

```
 Android-приложение ──WireGuard (UDP 51820)──┐
 (Kotlin, Compose)  ──NQX/QUIC (UDP 8443)────┤      ┌────────────────────────────┐
                    ──NQX/TLS  (TCP 8443)────┼────► │ nyqorix-node (VPS)         │──► интернет (NAT)
 Linux-клиент (nyqorix-client) ──────────────┘      │ WireGuard + NQX + nftables │
                                                    └────────────┬───────────────┘
                                                      127.0.0.1  │ состояние / отчёты
                                                    ┌────────────▼───────────────┐
                                 nyqctl ──────────► │ nyqorix-control            │ SQLite
                                                    │ устройства, профили, API   │
                                                    └────────────────────────────┘
```

| Каталог | Что внутри |
|---|---|
| `protocol/nqx-proto` | формат сообщений NQX: кодирование, проверка, ICMP |
| `protocol/nqx-transport` | сессии NQX поверх QUIC (quinn) и TLS/TCP (rustls) |
| `protocol/fuzz` | fuzzing парсеров (cargo-fuzz) |
| `server/` | `nyqorix-node`: движок сервера (WireGuard, NQX, nftables, метрики) |
| `control-plane/` | `nyqorix-control` (API, SQLite) и `nyqctl` (командная строка) |
| `common/nyqorix-common` | профили, ключи, общие типы API |
| `common/netadapt` | выбор транспорта, повторы, диагностика (общая логика с Android) |
| `clients/linux` | `nyqorix-client`: Linux-клиент и диагностика |
| `clients/android-native` | NQX для Android (Rust, JNI) |
| `android/` | приложение (`app/`) и общая логика на Kotlin (`core/`) |
| `deploy/` | установка, обновление, откат, резервные копии, службы systemd |
| `tests/lab` | лабораторный стенд и сценарии |
| `tests/deploy` | проверка установки на «чистом сервере» (контейнер с systemd) |
| `tools/labnet` | эмулятор сети: потери, задержка, полоса, дубли, повторы |
| `benchmarks/` | сравнение NQX и WireGuard, отчёты |
| `docs/` | руководства и справочники |

## Что уже проверено

| | Результат |
|---|---|
| Rust: форматирование, clippy, 104 теста | проходят (локально и в CI) |
| Kotlin core: общие тест-векторы с Rust | 18 тестов проходят |
| Android APK (debug + release + lint) | собирается в CI с нативной библиотекой NQX |
| Fuzzing парсеров NQX | 262 млн запусков без сбоев |
| Лабораторные сценарии (S1–S20) | 65 проверок пройдено, 0 провалено, 1 пропущена (IPv6 — локальное ядро без IPv6; в CI IPv6 проходит) |
| Установка, обновление, откат, резервное копирование (systemd) | 27 проверок пройдено; вместе с порталом (`--portal`, Caddy) — 59/59 (2026-10-17, после переименования) |
| Зависимости: уязвимости и лицензии (cargo-deny) | без замечаний |

> Эти прогоны и измерения выполнены до переименования проекта — под
> прежними названиями AetherVPN и AVP (ALPN `avp/1`). Числа приведены без
> изменений.

Цифры производительности — в [benchmarks/](benchmarks/) и
[TESTING.md](TESTING.md). Это лабораторные измерения на одной машине, не
обещание скорости в реальной сети.

## Документация

| Документ | О чём |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | компоненты, решения, порядок реализации |
| [NQX_SPEC.md](NQX_SPEC.md) | спецификация протокола NQX |
| [SECURITY.md](SECURITY.md) | принципы безопасности, как сообщить об уязвимости |
| [TESTING.md](TESTING.md) | как запускать тесты, 18 обязательных сценариев, результаты |
| [CHANGELOG.md](CHANGELOG.md) | история изменений |
| [docs/BEGINNER_GUIDE.md](docs/BEGINNER_GUIDE.md) | руководство для новичка |
| [docs/OPERATIONS.md](docs/OPERATIONS.md) | эксплуатация сервера |
| [docs/THREAT_MODEL.md](docs/THREAT_MODEL.md) | модель угроз |
| [docs/INCIDENT_RESPONSE.md](docs/INCIDENT_RESPONSE.md) | реагирование на инциденты |
| [docs/NETWORK_ADAPTATION.md](docs/NETWORK_ADAPTATION.md) | выбор транспорта, переподключение, диагностика |
| [docs/PROFILE_FORMAT.md](docs/PROFILE_FORMAT.md) | формат профиля устройства |
| [docs/CONTROL_PLANE_API.md](docs/CONTROL_PLANE_API.md) | API управления |
| [docs/STATUS.md](docs/STATUS.md) | что сделано, что проверено, известные ограничения |

## Сборка

```bash
cargo build --release --workspace          # сервер, панель управления, Linux-клиент
cargo test --workspace                     # тесты
scripts/release.sh                         # статический архив для VPS → dist/
sudo tests/lab/scenarios.sh                # лабораторные сценарии (root, Linux)
sudo scripts/local-stand.sh up             # стенд для ручных экспериментов
cd android && ./gradlew :app:assembleDebug # APK (нужен Android SDK)
```

Подробнее — приложение к [руководству новичка](docs/BEGINNER_GUIDE.md) и
[TESTING.md](TESTING.md).

## Принципы

* Никакой самодельной криптографии; секреты не хранятся в Git.
* VPN-трафик не маскируется и ограничения чужих сетей не обходятся.
  Если сеть не пропускает VPN, приложение честно об этом скажет.
* Ни одно утверждение о скорости или безопасности не делается без
  измерения или проверки.

## Лицензия

Владелец репозитория лицензию пока не выбрал. В `Cargo.toml` указано
`Apache-2.0` как предложение; перед публикацией выберите лицензию и
добавьте файл `LICENSE`. Используемые библиотеки — под разрешительными
лицензиями (проверяется `cargo-deny`, список в `deny.toml`).
