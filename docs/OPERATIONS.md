# Эксплуатация сервера Nyqorix VPN

Руководство администратора: требования, установка, обновление, откат,
резервные копии, мониторинг, межсетевые экраны и типичные проблемы.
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

## 3. Службы и права

| Служба | Пользователь | Привилегии | Оценка `systemd-analyze security` |
|---|---|---|---|
| `nyqorix-control` | nyqorix | никаких | 1.3 |
| `nyqorix-node` | nyqorix | только `CAP_NET_ADMIN`, `CAP_NET_BIND_SERVICE`; `/dev/net/tun` | 2.4 |
| `nyqorix-backup.timer` | root | ежедневно в 03:17 (± 30 мин) | — |
| `nyqorix-healthcheck.timer` | root | каждые 5 минут, проблемы пишутся в журнал | — |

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
ufw), `--no-start`, `--yes`.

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
  `/etc/nyqorix` (настройки, токены, ключи сервера), кеш узла.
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

## 10. Типичные проблемы

| Симптом | Где смотреть | Причина и решение |
|---|---|---|
| Клиент: «Сервер не отвечает» | порты в панели провайдера, ufw | порт не открыт; `ss -ulnp \| grep 51820` на сервере |
| Подключается, но сайты не открываются | `healthcheck.sh`, `nft list table inet nyqorix` | выключена пересылка, или другой межсетевой экран режет FORWARD (§8) |
| «Устройство не зарегистрировано» сразу после выдачи | — | узел подхватит устройство в течение ~5 с; приложение повторит само |
| «Подлинность сервера не подтверждена» | — | ключи сервера сменились (переустановка без восстановления копии) — выдайте профили заново |
| `healthcheck`: «нет резервной копии» | `systemctl list-timers` | проверьте `nyqorix-backup.timer`, место на диске |
| Узел не стартует: `Address family not supported` | — | исправлено: без IPv6 в ядре `[::]` автоматически заменяется на `0.0.0.0` |
| Узел не стартует после обновления | `journalctl -u nyqorix-node -n 50` | `update.sh` откатит сам; ручной откат — `rollback.sh` |
