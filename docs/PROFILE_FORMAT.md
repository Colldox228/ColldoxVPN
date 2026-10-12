# Формат профиля устройства (версия 1)

Профиль — всё, что нужно приложению для подключения: адреса серверов,
публичные ключи серверов и **закрытые ключи этого устройства**. Профиль
выдаёт control plane (`aetherctl device add`). Один профиль — одно
устройство.

> Профиль — секрет, как пароль. Он передаётся QR-кодом с экрана сервера
> или ссылкой по защищённому каналу. На телефоне он хранится
> зашифрованным ключом Android Keystore (AES-256-GCM, файл в
> `noBackupFilesDir`, не попадает в резервные копии Android). В журналы
> приложения и сервера ключи не пишутся: строки проходят через `Redactor`,
> а ошибки разбора не цитируют входные данные.

## Представления

* **JSON** (файл `.aether` или `.json`, до 16 КиБ).
* **Ссылка** `aether://import/<base64url(JSON) без '='>` — её же содержит
  QR-код. Приложение регистрирует схему `aether://import/…`; ссылка,
  открытая из другого приложения, **всегда** требует подтверждения
  пользователя.

## Поля

| Поле | Тип | Обязательно | Описание |
|---|---|---|---|
| `v` | число | да | версия формата, сейчас `1` |
| `provider` | строка 1–64 | да | название сервиса (показывается в приложении) |
| `device_id` | строка | да | UUID устройства в control plane |
| `device_name` | строка | да | имя, данное администратором |
| `issued_at` | число | да | время выдачи (Unix, с); используется для окна `provisioning` |
| `wg_private_key` | base64 32 байта | да | **секрет**: ключ WireGuard устройства |
| `wg_preshared_key` | base64 32 байта | да | **секрет**: PSK WireGuard (постквантовый «слой» WireGuard) |
| `avp_key_seed` | base64 32 байта | да | **секрет**: зерно ключа Ed25519 для AVP |
| `wg_probe_key` | base64 32 байта | нет | **секрет**: ключ только для диагностики (пир без разрешённых адресов) |
| `dns` | массив IP, 0–4 | да | DNS-серверы внутри туннеля |
| `servers` | массив, 1–32 | да | серверы (ниже) |
| `policy.allowed_transports` | массив | нет | разрешённые транспорты; пусто — все, что есть в профиле |
| `policy.allow_experimental` | bool | нет | разрешён ли экспериментальный AVP (по умолчанию `false`) |

### Сервер (`servers[]`)

| Поле | Описание |
|---|---|
| `id`, `name` | идентификатор и отображаемое имя |
| `country` | ISO 3166 alpha-2 (`DE`), необязательно |
| `host` | IP-адрес или DNS-имя для подключения |
| `egress_ips` | внешние адреса сервера («ваш IP» в приложении) |
| `wg.port`, `wg.alt_ports` | порт WireGuard и до 8 дополнительных портов, которые администратор сам открыл на сервере |
| `wg.public_key` | публичный ключ WireGuard сервера |
| `wg.ipv4`, `wg.ipv6` | адреса устройства в туннеле (хотя бы один) |
| `wg.mtu` | 1280–1500 |
| `wg.gateway` | адрес сервера в туннеле (измерение задержки, тест скорости) |
| `avp.quic_port`, `avp.tls_port` | порты AVP/QUIC и AVP/TLS (хотя бы один) |
| `avp.pins` | 1–4 SHA-256 открытого ключа сервера (64 hex-символа в нижнем регистре). Сервер, чей ключ не совпал, отвергается — это защита от перехвата |

## Совместимость

* Неизвестные поля **игнорируются**: старое приложение принимает профиль
  нового сервера. Вектор `tests/vectors/profile/valid-with-unknown-fields.json`.
* Другая версия `v` отвергается с понятным сообщением «обновите приложение».
* Ограничения проверяются одинаково в Rust (`common/aether-common/src/profile.rs`)
  и Kotlin (`android/core/.../profile/Profile.kt`). Общие векторы:
  `tests/vectors/profile/{valid.json, valid.link, invalid.json}`.

## Выпуск, перевыпуск, отзыв

| Действие | Команда | Что происходит |
|---|---|---|
| Выдать | `aetherctl device add "Имя"` | новые ключи; профиль показывается **один раз** (QR и ссылка) |
| Перевыпустить | `aetherctl device reissue <id>` | новые ключи; старый профиль перестаёт работать |
| Отозвать | `aetherctl device revoke <id> [--reason …]` | узлы закрывают сессии с `DEVICE_REVOKED`; клиент останавливается и объясняет причину |
| Удалить запись | `aetherctl device purge <id>` | только после отзыва |

Control plane хранит **только публичные** ключи устройств и PSK (PSK нужен
серверу WireGuard). Закрытые ключи устройства существуют только в выданном
профиле.

## Пример (ключи — фиктивные тестовые значения)

```json
{
  "v": 1,
  "provider": "AetherVPN",
  "device_id": "4f8e2a8e-0d3c-4bd3-9a51-1f0c3e9c2b10",
  "device_name": "Телефон Ани",
  "issued_at": 1760000000,
  "wg_private_key": "ERERERERERERERERERERERERERERERERERERERERERE=",
  "wg_preshared_key": "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI=",
  "avp_key_seed": "MzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzM=",
  "dns": ["1.1.1.1"],
  "servers": [{
    "id": "fra-1", "name": "Frankfurt", "country": "DE", "host": "203.0.113.10",
    "wg": { "port": 51820, "public_key": "REREREREREREREREREREREREREREREREREREREREREQ=",
            "ipv4": "10.66.0.5/32", "mtu": 1420, "gateway": "10.66.0.1" },
    "avp": { "quic_port": 8443, "tls_port": 8443,
             "pins": ["abababababababababababababababababababababababababababababababab"] }
  }],
  "policy": { "allowed_transports": [], "allow_experimental": false }
}
```
