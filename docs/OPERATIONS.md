# Эксплуатация сервера Nyqorix VPN

Руководство администратора: требования, установка, обновление, откат,
резервные копии, мониторинг, межсетевые экраны, портал (Telegram-бот и
сайт, раздел 10) и типичные проблемы.
Пошаговая инструкция для новичка — в [BEGINNER_GUIDE.md](BEGINNER_GUIDE.md).

## 1. Требования к серверу

| | Минимум | Комментарий |
|---|---|---|
| ОС | Ubuntu 22.04 или 24.04 LTS, x86_64 | бинарники статические (musl) и запустятся на другом Linux, но установщик проверялся на Ubuntu 24.04 |
| Виртуализация | KVM / Xen / VMware (полноценное ядро) | на контейнерных VPS (OpenVZ, LXC) часто нет модуля WireGuard, `/dev/net/tun` и части sysctl; установщик предупредит, но работоспособность там не гарантируется |
| CPU / RAM | 1 vCPU / 512 МБ | в лаборатории узел занимал ≈ 11–13 МБ памяти (50 одновременных сессий; 10 минут под нагрузкой) |
| Диск | 1 ГБ свободно | база устройств и резервные копии — килобайты–мегабайты |
| Сеть | публичный IPv4 (или проброс портов), опционально IPv6 | если IPv6 нет, IPv6 клиентов блокируется, а не утекает мимо VPN |
| Порты | 51820/udp, 8443/udp, 8443/tcp | откройте их и в панели провайдера (security group) |

## 2. Раскладка файлов

| Путь | Содержимое | Владелец, права |
|---|---|---|
| `/opt/nyqorix/releases/<версия>/` | бинарники, скрипты, документация | root, только чтение |
| `/opt/nyqorix/current` | ссылка на активную версию | — |
| `/etc/nyqorix/node.toml`, `control.toml` | настройки (без секретов) | root:nyqorix 0640 |
| `/etc/nyqorix/admin.token`, `node.token` | токены API | nyqorix 0600 |
| `/etc/nyqorix/keys/` | закрытые ключи сервера (WireGuard, NQX) | nyqorix 0700/0600 |
| `/etc/nyqorix/backup.pass` | пароль резервных копий (если не задан ключ gpg) | root 0600 |
| `/var/lib/nyqorix/` | база устройств `control.db`, кеш состояния узла | nyqorix 0700 |
| `/var/backups/nyqorix/` | зашифрованные резервные копии | root 0700 |
| `/etc/sysctl.d/90-nyqorix.conf` | пересылка пакетов, буферы UDP | — |
| `/etc/nyqorix/portal.toml` | настройки портала (без секретов) | root:nyqorix-portal 0640 |
| `/etc/nyqorix/portal/` | секреты портала: `bot.token`, `control.token`, `webhook.secret`, `cryptobot.token` | nyqorix-portal 0700/0600 |
| `/etc/nyqorix/portal.token` | тот же токен портала — копия для control plane | nyqorix 0600 |
| `/var/lib/nyqorix-portal/` | база портала `portal.db` (пользователи, балансы, платежи), `downloads/` (APK) | nyqorix-portal 0700 |

## 3. Службы и права

| Служба | Пользователь | Привилегии | Оценка `systemd-analyze security` |
|---|---|---|---|
| `nyqorix-control` | nyqorix | никаких | 1.3 |
| `nyqorix-node` | nyqorix | только `CAP_NET_ADMIN`, `CAP_NET_BIND_SERVICE`; `/dev/net/tun` | 2.4 |
| `nyqorix-backup.timer` | root | ежедневно в 03:17 (± 30 мин) | — |
| `nyqorix-healthcheck.timer` | root | каждые 5 минут, проблемы пишутся в журнал | — |
| `nyqorix-portal` (если установлен) | nyqorix-portal | никаких; из `/etc/nyqorix` видит только свои файлы | 1.1 (тест развёртывания, 2026-10-17) |

Работа узла без root проверена в лабораторном сценарии S20 и в тесте
развёртывания. Оценки `systemd-analyze security` и цифры памяти выше
получены до переименования проекта (см. [CHANGELOG.md](../CHANGELOG.md)),
когда службы назывались по-старому; числа приведены без изменений.

```bash
systemctl status nyqorix-node nyqorix-control
journalctl -u nyqorix-node -f               # журнал узла в реальном времени
sudo /opt/nyqorix/current/deploy/healthcheck.sh
```

## 4. Установка

```bash
tar xzf nyqorix-<версия>-x86_64.tar.gz && cd nyqorix-<версия>-x86_64
sudo ./deploy/install.sh --dry-run          # только показать план
sudo ./deploy/install.sh --country NL       # установить (спросит подтверждение)
```

Параметры: `--public-host` (адрес для клиентов; обязателен, если сервер за
NAT), `--server-id`, `--server-name`, `--country`, `--experimental`
(разрешить NQX в новых профилях), `--configure-firewall` (добавить правила
ufw), `--no-start`, `--yes`. Портал (Telegram-бот, сайт, личный кабинет,
админка): `--portal --bot-token-file <файл> --owner <tg_id> [--domain …]`,
см. §10.

Повторный запуск безопасен. Существующие настройки, ключи, токены и база
**не перезаписываются**. Это проверяется в тесте развёртывания
сравнением контрольных сумм.

## 5. Обновление и откат

```bash
sudo /opt/nyqorix/current/deploy/update.sh nyqorix-<новая>-x86_64.tar.gz
sudo /opt/nyqorix/current/deploy/rollback.sh            # на предыдущую рабочую версию
sudo /opt/nyqorix/current/deploy/rollback.sh <версия>   # на конкретную
```

Что делает `update.sh`:

1. проверяет контрольную сумму (`.sha256` рядом с архивом);
2. проверяет, что новые бинарники запускаются и принимают текущий
   `node.toml`;
3. делает резервную копию;
4. переключает `current` и перезапускает службы;
5. если за 30 с службы не стали здоровыми, **сам возвращает** прежнюю
   версию.

Откат выбирает только версии, которые успешно работали (метка `.ok`).
Если новая версия успела обновить схему базы, старая откажется её
открывать (защита от порчи данных). `rollback.sh` тогда подскажет
восстановить копию, сделанную перед обновлением.

**Клиенты при обновлении сервера.** WireGuard-клиенты продолжают работу,
потому что интерфейс `wg0` не пересоздаётся (лаб. S8). NQX-клиенты
получают `SERVER_SHUTDOWN` и переподключаются автоматически, с разбросом
задержек.

**Обновление Android-приложения** — установка нового APK поверх старого,
подписанного тем же ключом. Профиль сохраняется: он зашифрован ключом
Keystore, который переживает обновление.

## 6. Резервные копии

```bash
sudo /opt/nyqorix/current/deploy/backup.sh               # сделать копию сейчас
sudo cat /etc/nyqorix/backup.pass                        # пароль — сохраните ВНЕ сервера
scp root@сервер:/var/backups/nyqorix/nyqorix-*.gpg .   # унести копию
sudo /opt/nyqorix/current/deploy/restore.sh /путь/nyqorix-….tar.gz.gpg
```

* В копии: база устройств (онлайн-копия SQLite с проверкой целостности),
  `/etc/nyqorix` (настройки, токены, ключи сервера), кеш узла. Если
  установлен портал — и его база `portal.db` (такая же онлайн-копия) с
  настройками и секретами `/etc/nyqorix/portal*`. Загруженный в админке
  APK в копию не входит: после восстановления на новом сервере загрузите
  его заново (`/admin/app`).
* Шифрование включено всегда. По умолчанию это AES-256 (gpg) с паролем
  из `backup.pass`. Лучше задать открытый ключ: строка
  `GPG_RECIPIENT=you@example.com` в `/etc/nyqorix/backup.conf`
  (сначала `gpg --import` открытого ключа). Тогда расшифровать копию
  можно только вашим закрытым ключом, который на сервере не хранится.
* Хранятся последние 14 копий. `restore.sh` сохраняет текущие файлы
  рядом (`*.before-restore-<время>`), поэтому восстановление можно
  отменить.
* Без ключей сервера все выданные профили перестанут работать (у
  клиентов закреплён ключ сервера). **Храните копию вне сервера.**

## 7. Мониторинг

* `http://127.0.0.1:9810/health` — состояние узла (JSON), только локально.
* `http://127.0.0.1:9810/metrics` — метрики Prometheus. Основные:

| Метрика | Значение |
|---|---|
| `nyqorix_up`, `nyqorix_uptime_seconds` | узел работает |
| `nyqorix_control_last_sync_age_seconds`, `nyqorix_control_sync_failures` | связь с control plane |
| `nyqorix_wg_peers`, `nyqorix_nqx_sessions` | подключённые устройства |
| `nyqorix_nqx_handshakes_ok_total` / `_failed_total` | рукопожатия |
| `nyqorix_nqx_auth_unknown_total`, `nyqorix_nqx_auth_revoked_total` | попытки неизвестных и отозванных устройств |
| `nyqorix_nqx_refused_rate_limit_total` | срабатывания ограничения частоты |
| `nyqorix_nqx_drop_spoofed_total`, `_malformed_total` | отброшенные поддельные и битые пакеты |
| `nyqorix_nqx_rx_bytes_total`, `nyqorix_nqx_tx_bytes_total` | трафик NQX |

Чтобы собирать метрики с другой машины, используйте SSH-туннель или
агент Prometheus на самом сервере. Не открывайте порт 9810 в интернет.

## 8. Межсетевые экраны

Узел управляет **только** своей таблицей nftables `inet nyqorix`: NAT,
пересылка для VPN-сетей, ограничение MSS, порты VPN. Чужие правила он не
трогает. Но пакет, отброшенный любым другим межсетевым экраном, всё равно
будет отброшен. Поэтому:

* **ufw**: `install.sh` покажет команды или выполнит их с
  `--configure-firewall`:
  ```bash
  sudo ufw allow 51820/udp; sudo ufw allow 8443/udp; sudo ufw allow 8443/tcp
  sudo ufw route allow in on wg0 out on eth0
  sudo ufw route allow in on nqx0 out on eth0
  ```
  (`eth0` замените на внешний интерфейс: `ip route show default`).
* **firewalld** (команды не проверялись на стенде):
  ```bash
  sudo firewall-cmd --permanent --add-port=51820/udp --add-port=8443/udp --add-port=8443/tcp
  sudo firewall-cmd --permanent --zone=trusted --add-interface=wg0 --add-interface=nqx0
  sudo firewall-cmd --permanent --add-masquerade
  sudo firewall-cmd --reload
  ```
* **Docker** ставит в iptables политику `FORWARD DROP`. Разрешите
  VPN-трафик в цепочке `DOCKER-USER` (команды не проверялись на стенде):
  ```bash
  sudo iptables -I DOCKER-USER -i wg0 -o eth0 -j ACCEPT
  sudo iptables -I DOCKER-USER -i nqx0 -o eth0 -j ACCEPT
  sudo iptables -I DOCKER-USER -o wg0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
  sudo iptables -I DOCKER-USER -o nqx0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
  ```
  Чтобы правила сохранились после перезагрузки, используйте
  `iptables-persistent`.

## 9. Несколько серверов

Один control plane может обслуживать несколько узлов:

1. на главном сервере: `nyqctl server add --id ams-1 --name Amsterdam
   --host <IP> --token-out ams-1.token`;
2. на новом сервере — `install.sh`, затем в `/etc/nyqorix/node.toml`
   указать `control.url` главного сервера, скопировать токен в
   `/etc/nyqorix/node.token` (0600, владелец nyqorix) и остановить
   локальный control plane (`systemctl disable --now nyqorix-control`);
3. API узлов главного сервера (`node_listen`) должен быть доступен
   **только** по частной сети или через WireGuard-туннель управления
   между серверами.

**Не проверено.** Модель данных и API поддерживают несколько узлов, выбор
сервера клиентом покрыт модульными тестами, но стенд с несколькими
узлами не запускался ни в лаборатории, ни на VPS. Все тесты используют
один узел.

## 10. Портал: Telegram-бот, сайт, личный кабинет, админка

Портал (`nyqorix-portal`) — отдельная служба на том же сервере: бот
продаёт подписки (баланс, Telegram Stars, CryptoBot), выдаёт профили,
сайт повторяет функции бота и даёт админку. Устройства он создаёт в
control plane через отдельный токен, закрытые ключи не хранит.
Проектирование — [PORTAL_DESIGN.md](PORTAL_DESIGN.md).

### Установка

1. Создайте бота в [@BotFather](https://t.me/BotFather) (`/newbot`) и
   сохраните токен в файл на сервере (например `/root/bot.token`, права
   600). Узнайте свой Telegram id (например, у @userinfobot).
2. Установите (можно поверх уже работающего сервера — VPN-часть не
   меняется):

```bash
# Без домена: сайт только на 127.0.0.1:8090, бот — long polling, в интернет ничего не открывается
sudo ./deploy/install.sh --portal --bot-token-file /root/bot.token --owner 123456789

# С доменом (A-запись уже указывает на сервер): после отдельного вопроса ставит Caddy,
# получает сертификат, открывает 80/443 (в ufw — только с --configure-firewall), бот — webhook
sudo ./deploy/install.sh --portal --bot-token-file /root/bot.token --owner 123456789 --domain vpn.example.com
```

Дополнительно: `--cryptobot-token-file <файл>` — приём оплаты через
CryptoBot (токен Crypto Pay из @CryptoBot → Crypto Pay → My Apps; адрес
webhook там же: `https://<домен>/pay/cryptobot`, без домена портал раз в
минуту опрашивает счета сам), `--bot-api-url <URL>` — свой сервер Bot
API. `--owner` можно повторить. Повторный запуск с `--portal` ничего не
перезаписывает; параметры `--domain`, `--bot-api-url`,
`--cryptobot-token-file`, `--owner` меняют только свои ключи в
`portal.toml`, `--bot-token-file` заменяет токен бота. После установки
файл с токеном бота больше не нужен (`shred -u /root/bot.token`).

С доменом: в @BotFather выполните `/setdomain` → ваш бот → `vpn.example.com`,
иначе кнопка входа через Telegram на сайте не работает (вход по ссылке
из бота работает всегда). Если в `/etc/caddy/Caddyfile` уже есть ваша
конфигурация, установщик её не трогает: он пишет
`/etc/caddy/nyqorix-portal.caddy` и просит добавить строку
`import /etc/caddy/nyqorix-portal.caddy`. Access-лог Caddy выключен:
одноразовые ссылки входа передаются в адресе. На Ubuntu 22.04 пакета
`caddy` в репозиториях нет — установщик покажет ссылку на инструкцию
Caddy; после установки Caddy запустите `install.sh` с теми же
параметрами ещё раз.

### Вход в админку

* Владелец пишет боту `/admin` — бот присылает одноразовую ссылку
  (10 минут). Без домена бот присылает команду туннеля и локальную
  ссылку.
* Из консоли сервера:

```bash
sudo nyqorix-portal login-link --admin 123456789     # одноразовая ссылка в админку
sudo nyqorix-portal login-link 555000111             # в личный кабинет пользователя (он должен был написать боту)
ssh -L 8090:127.0.0.1:8090 root@сервер               # без домена: туннель, затем откройте ссылку на своём компьютере
```

* Добавить владельца: `sudo nyqorix-portal add-owner <tg_id>` и
  `sudo systemctl restart nyqorix-portal`. Владельцы назначают
  администраторов в карточке пользователя в админке.
* Ссылка открывает страницу с кнопкой «Войти» (сам переход по ссылке
  токен не тратит — превью ссылок в мессенджерах его не съедят).

### Токен портала для control plane

Портал обращается к API control plane (127.0.0.1:7800) отдельным
токеном — его можно отозвать, не трогая токен администратора; в аудите
control plane его действия помечены `portal`. Обе службы принимают
только файл с секретом с правами 0600, принадлежащий им самим, поэтому
один и тот же токен лежит в двух файлах:

| Файл | Владелец | Кто читает |
|---|---|---|
| `/etc/nyqorix/portal.token` | nyqorix, 0600 | control plane (`portal_token_file` в `control.toml`) |
| `/etc/nyqorix/portal/control.token` | nyqorix-portal, 0600 | портал (`control.token_file` в `portal.toml`) |

```bash
sudo /opt/nyqorix/current/deploy/portal-token.sh check    # оба на месте, совпадают, 0600
sudo /opt/nyqorix/current/deploy/portal-token.sh rotate   # новый токен в оба файла, перезапуск обеих служб
sudo /opt/nyqorix/current/deploy/portal-token.sh sync     # скопировать токен control plane порталу
```

При смене портал на несколько секунд останавливается, чтобы не
предъявить старый токен перезапущенному control plane (неудачные попытки
засчитываются в защиту от подбора). `healthcheck.sh` сообщает, если
файлы разошлись.

### Обслуживание

* Журнал: `journalctl -u nyqorix-portal` (без токенов и профилей).
  Проверка настроек: `sudo nyqorix-portal check-config`.
* Состояние: `curl -s http://127.0.0.1:8090/healthz` → `{"status":"ok"}`;
  `healthcheck.sh` проверяет службу, `/healthz`, права секретов и
  совпадение токенов.
* `update.sh` проверяет, что новая версия принимает `portal.toml`, и
  перезапускает портал вместе с остальными службами (откат — если
  портал не поднялся); `rollback.sh` тоже. Схему `portal.db` новая
  версия обновляет сама, старая версия такую базу не откроет — тогда
  поможет копия, сделанная перед обновлением.
* Резервные копии (§6) включают `portal.db` и `/etc/nyqorix/portal*`.
* `uninstall.sh` удаляет службу портала (база и настройки остаются, с
  `--purge` — удаляются вместе с пользователем `nyqorix-portal`) и
  возвращает Caddyfile, найденный при установке; пакет `caddy` остаётся.
* Служба `nyqorix-portal`: без capabilities, `ProtectSystem=strict`,
  запись только в `/var/lib/nyqorix-portal`; `/etc/nyqorix` внутри
  службы — пустая tmpfs, в которую подключены только `portal.toml` и
  `portal/` (токены control plane, ключи сервера и пароль копий для
  портала не существуют).

### Типичные проблемы портала

| Симптом | Где смотреть | Причина и решение |
|---|---|---|
| Служба не стартует: `cannot get the bot name from Telegram` | `journalctl -u nyqorix-portal -n 50` | нет связи с api.telegram.org или неверный токен бота; проверьте `curl -sI https://api.telegram.org`, токен — `install.sh --portal --bot-token-file …` |
| Бот молчит в режиме webhook | `/admin/bot` (getWebhookInfo) | домен не указывает на сервер, Caddy не получил сертификат (`journalctl -u caddy`), или закрыт 443 |
| Админка: «control plane недоступен» | `portal-token.sh check`, `journalctl -u nyqorix-control` | токены разошлись (`portal-token.sh sync`) или control plane остановлен |
| Кнопка Telegram на странице входа не появляется | — | не выполнен `/setdomain` в @BotFather; используйте вход по ссылке `/admin` из бота |

## 11. Типичные проблемы

| Симптом | Где смотреть | Причина и решение |
|---|---|---|
| Клиент: «Сервер не отвечает» | порты в панели провайдера, ufw | порт не открыт; `ss -ulnp \| grep 51820` на сервере |
| Подключается, но сайты не открываются | `healthcheck.sh`, `nft list table inet nyqorix` | выключена пересылка, или другой межсетевой экран режет FORWARD (§8) |
| «Устройство не зарегистрировано» сразу после выдачи | — | узел подхватит устройство в течение ~5 с; приложение повторит само |
| «Подлинность сервера не подтверждена» | — | ключи сервера сменились (переустановка без восстановления копии) — выдайте профили заново |
| `healthcheck`: «нет резервной копии» | `systemctl list-timers` | проверьте `nyqorix-backup.timer`, место на диске |
| Узел не стартует: `Address family not supported` | — | исправлено: без IPv6 в ядре `[::]` автоматически заменяется на `0.0.0.0` |
| Узел не стартует после обновления | `journalctl -u nyqorix-node -n 50` | `update.sh` откатит сам; ручной откат — `rollback.sh` |
