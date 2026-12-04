# Переход на версию 0.2

В версии 0.2 `edisglobal-com-mcp` перешёл на общую модель серверов семьи (крейт `mcp-kit`): инструменты переименованы, появились команды `auth`, `connect`, `call` и `toolsets`, а `ui` больше не создаёт профили и не принимает учётные данные. Сохранённое остаётся рабочим: прежние `profiles.toml`, учётные данные в системном хранилище и одобренные на macOS права читаются без переноса.

На этой странице: что переименовано, что изменилось в CLI и в ответах сервера, что делать после обновления.

## Что делать после обновления

1. Обновите бинарник и перезапустите MCP-клиент. Регистрация вида `edisglobal-com-mcp serve --profile default` работает как раньше: менять её не нужно.
2. Проверьте профиль: `edisglobal-com-mcp auth status --profile default`. Команда показывает, есть ли учётные данные (без значений), уровень доступа с учётом одобрения и наборы инструментов.
3. Если в промптах, скиллах или инструкциях агентов упоминаются старые имена инструментов (`kvm-power-state`, `order-services` и т. п.), замените их по таблице ниже. Вызов по старому имени не выполняется: сервер отвечает ошибкой с новым именем.

## Таблица соответствия

Имена инструментов теперь пишутся через подчёркивание, как у остальных серверов семьи: точка и дефисы функции снимка заменяются на `_`. Уровни доступа и наборы не изменились; `confirm` — инструмент выполняется только с `confirm: true`.

| Было | Стало | Набор | Уровень | Запрос |
| --- | --- | --- | --- | --- |
| `kvm-power-state` | `kvm_power_state` | `power` | чтение | kvm `POST /kvm/v2/get/power` |
| `kvm-power-on` | `kvm_power_on` | `power` | запись | kvm `POST /kvm/v2/set/poweron` |
| `kvm-power-off` | `kvm_power_off` | `power` | запись | kvm `POST /kvm/v2/set/poweroff` |
| `kvm-reset` | `kvm_reset` | `power` | запись | kvm `POST /kvm/v2/set/reset` |
| `kvm-soft-reset` | `kvm_soft_reset` | `power` | запись | kvm `POST /kvm/v2/set/soft_reset` |
| `kvm-images` | `kvm_images` | `install` | чтение | kvm `POST /kvm/v2/get/images` |
| `kvm-isos` | `kvm_isos` | `install` | чтение | kvm `POST /kvm/v2/get/isos` |
| `kvm-reinstall` | `kvm_reinstall` | `install` | удаление, `confirm` | kvm `POST /kvm/v2/set/reinstall` |
| `kvm-mount-iso` | `kvm_mount_iso` | `install` | запись | kvm `POST /kvm/v2/set/mount` |
| `kvm-unmount-iso` | `kvm_unmount_iso` | `install` | запись | kvm `POST /kvm/v2/set/umount` |
| `kvm-download-iso` | `kvm_download_iso` | `install` | запись | kvm `POST /kvm/v2/set/download_iso` |
| `kvm-config-get` | `kvm_config_get` | `vps` | чтение | kvm `POST /kvm/v2/get/config` |
| `kvm-config-set` | `kvm_config_set` | `vps` | запись | kvm `POST /kvm/v2/set/config` |
| `kvm-screenshot` | `kvm_screenshot` | `vps` | чтение | kvm `POST /kvm/v2/get/screenshot` |
| `kvm-details` | `kvm_details` | `vps` | чтение | kvm `POST /kvm/v2/get/details` |
| `kvm-all-details` | `kvm_all_details` | `vps` | чтение | kvm `POST /kvm/v2/get/all_details` |
| `kvm-traffic` | `kvm_traffic` | `vps` | чтение | kvm `POST /kvm/v2/get/traffic` |
| `kvm-cpu-usage` | `kvm_cpu_usage` | `vps` | чтение | kvm `POST /kvm/v2/get/cpu_usage` |
| `kvm-mount-details` | `kvm_mount_details` | `vps` | чтение | kvm `POST /kvm/v2/get/mount` |
| `kvm-pool-traffic` | `kvm_pool_traffic` | `traffic` | чтение | kvm `POST /kvm/v2/get/pool_traffic` |
| `kvm-refill-log` | `kvm_refill_log` | `traffic` | чтение | kvm `POST /kvm/v2/get/refill_log` |
| `kvm-autohydration-status` | `kvm_autohydration_status` | `traffic` | чтение | kvm `POST /kvm/v2/get/autohydration_status` |
| `kvm-autohydration-enable` | `kvm_autohydration_enable` | `traffic` | запись | kvm `POST /kvm/v2/set/autohydration_enable` |
| `kvm-autohydration-disable` | `kvm_autohydration_disable` | `traffic` | запись | kvm `POST /kvm/v2/set/autohydration_disable` |
| `kvm-pool-assign` | `kvm_pool_assign` | `traffic` | запись | kvm `POST /kvm/v2/set/additional_pool_traffic` |
| `kvm-vnc-status` | `kvm_vnc_status` | `settings` | чтение | kvm `POST /kvm/v2/get/vnc/status` |
| `kvm-vnc-enable` | `kvm_vnc_enable` | `settings` | запись | kvm `POST /kvm/v2/set/vnc/enable` |
| `kvm-vnc-disable` | `kvm_vnc_disable` | `settings` | запись | kvm `POST /kvm/v2/set/vnc/disable` |
| `kvm-vnc-keyboard` | `kvm_vnc_keyboard` | `settings` | запись | kvm `POST /kvm/v2/set/vnc/keyboard` |
| `ptr-get` | `ptr_get` | `dns` | чтение | kvm `POST /get/ptr` |
| `ptr-set` | `ptr_set` | `dns` | запись | kvm `POST /set/ptr` |
| `ptr-delete` | `ptr_delete` | `dns` | удаление, `confirm` | kvm `POST /del/ptr` |
| `hooks-get` | `hooks_get` | `settings` | чтение | kvm `POST /kvm/v2/hooks/get` |
| `hooks-set` | `hooks_set` | `settings` | запись | kvm `POST /kvm/v2/hooks/set` |
| `hooks-delete` | `hooks_delete` | `settings` | удаление, `confirm` | kvm `POST /kvm/v2/hooks/del` |
| `order-services` | `order_services` | `order` | чтение | order `POST /kvm/v2/get/services` |
| `order-locations` | `order_locations` | `order` | чтение | order `POST /kvm/v2/get/locations` |
| `order-products` | `order_products` | `order` | чтение | order `POST /kvm/v2/get/products` |
| `order-billingcycles` | `order_billingcycles` | `order` | чтение | order `POST /kvm/v2/get/billingcycles` |
| `order-paymentmethods` | `order_paymentmethods` | `order` | чтение | order `POST /kvm/v2/get/paymentmethods` |
| `order-balance` | `order_balance` | `order` | чтение | order `POST /kvm/v2/get/account-balance` |
| `order-serviceid` | `order_serviceid` | `order` | чтение | order `POST /kvm/v2/get/serviceid` |
| `order-kvmid` | `order_kvmid` | `order` | чтение | order `POST /kvm/v2/get/kvmid` |
| `order-create` | `order_create` | `order` | удаление, `confirm` | order `POST /kvm/v2/add/order` |
| `order-upgrade` | `order_upgrade` | `order` | удаление, `confirm` | order `POST /kvm/v2/add/upgrade` |
| `order-cancel` | `order_cancel` | `order` | удаление, `confirm` | order `POST /kvm/v2/cancel/product` |
| `lg-ping` | `lg_ping` | `looking-glass` | чтение | looking-glass `GET /api/v1/ping` |
| `lg-port` | `lg_port` | `looking-glass` | чтение | looking-glass `GET /api/v1/port` |
| `lg-probes` | `lg_probes` | `looking-glass` | чтение | looking-glass `POST /api/v1/probes` |
| `lg-location` | `lg_location` | `looking-glass` | чтение | looking-glass `GET /api/v1/location` |
| `lg-locations` | `lg_locations` | `looking-glass` | чтение | looking-glass `GET /api/v1/locations` |
| `lg-client` | `lg_client` | `looking-glass` | чтение | looking-glass `GET /api/v1/client` |
| `kvm-replace-disk` | `kvm_replace_disk` | `install` | удаление, `confirm` | kvm `POST /kvm/v2/upload_qcow2` |
| `order-ip-change` | `order_ip_change` | `order` | удаление, `confirm` | order `POST /kvm/v2/add/standard_ip_change` |

Кроме того, у сервера появились инструменты, которых не было:

| Инструмент | Что делает |
| --- | --- |
| `api_search` | Поиск операций EDIS по словам на английском и русском (`reinstall`, `перезагрузка`, `/kvm/v2/get/power`), в том числе операций выключенных наборов и выше уровня доступа профиля, с подсказкой, что их включает. С `tool_name` — полная схема аргументов одной операции; старые имена тоже принимаются. |
| `api_request` | Запрос к любому пути Management API (`api: kvm`, с `kvm_id`), Order API (`api: order`) или Looking Glass (`api: looking-glass`) в пределах уровня доступа. Уровень определяется по пути из снимка; путь вне снимка считается удалением и требует `confirm: true`. Учётные данные, подпись сессии и `api_host` сервер подставляет сам: передавать их нельзя. |
| `list_toolsets`, `enable_toolset`, `disable_toolset` | Только если в профиле включены наборы по запросу: агент сам включает и выключает наборы инструментов. |

## Изменения CLI

| Было (0.1) | Стало (0.2) |
| --- | --- |
| `ui` создаёт профиль, спрашивает email и пароль, меняет уровень доступа и удаляет профиль | `auth login --profile <имя>` — сохранить email и пароль (с проверкой входом в EDIS) и создать профиль, если его нет. `connect claude-code` или `connect codex` — то же и регистрация сервера в клиенте. `ui` — настройки существующих профилей (уровень доступа, каталоги файлов, наборы, наборы по запросу, таймаут, предел ответа, логи), регистрации в клиентах, проверка входа и вызов инструментов. `auth logout --profile <имя> --forget` — удалить учётные данные, профиль и одобренные права. |
| — | `auth status` — состояние профиля без секретов. |
| — | `call [--profile <имя>] [<инструмент> аргумент=значение ...]` — вызов инструментов из консоли с настройками профиля; без инструмента — список инструментов. |
| — | `toolsets` — список наборов инструментов. |
| `serve --profile <имя>` | Без изменений. Других параметров у `serve` нет; флаги, которые есть у других серверов семьи (`--allow-write`, `--toolsets`, `--http` и т. п.), отклоняются с подсказкой, где теперь эта настройка. |

Профиль по умолчанию для `connect` — имя клиента (`claude-code`, `codex`). Профиль `default`, созданный версией 0.1, подключается явно: `edisglobal-com-mcp connect claude-code --profile default` — сохранённые учётные данные используются повторно, ввод не нужен.

## Изменения ответов

- **Фильтр `jq`.** Инструменты операций и `api_request` принимают необязательный аргумент `jq` — фильтр (диалект jaq), который применяется к JSON-ответу до возврата агенту, например `[.data[] | {kvm_id, status}]` для `order_services`. Фильтр выполняется в отдельном процессе с ограничением времени.
- **Предел размера ответа.** Ответ больше предела профиля (по умолчанию 256 КиБ) отклоняется с ошибкой: сузьте его фильтром `jq` или сохраните в файл. Предел меняется в `ui`.
- **`save_to`.** Инструменты операций и `api_request` могут сохранить JSON-ответ (после `jq`) в новый локальный файл вместо возврата агенту. Файл должен быть внутри разрешённых каталогов (рабочий каталог сервера, временный каталог системы и каталоги профиля); существующие файлы не перезаписываются.
- **Учётные данные в ответах.** Поля, похожие на учётные данные (`pw`, `password`, `signature`, токены и т. п.), заменяются на `[redacted]`, а значение пароля профиля вырезается из любого текста ответа и ошибок. Если что-то вырезано, в ответе есть примечание.
- **Неизвестные аргументы** отклоняются до запроса с перечнем допустимых.
- Постраничной выдачи у API EDIS нет, поэтому обёртки `pagination` в ответах нет.
- **Предел ответа уменьшился с 1 МиБ до 256 КиБ** (общее значение по умолчанию у серверов семьи). Больше всего это касается `kvm_screenshot`: картинка приходит внутри JSON и может не поместиться. Сохраните скриншот через `save_to` (в файл предел ответа агенту не действует) или поднимите предел профиля в `ui`.
- **Ошибки изменяющих запросов.** Если у инструмента уровня записи или удаления оборвалась сеть, истёк таймаут или EDIS ответил 5xx, сервер больше не советует повторить: результат неизвестен, запрос мог выполниться. Агенту нужно проверить состояние (`kvm_details`, `kvm_power_state`, `order_services`) и только потом решать, повторять ли.

## Таймауты

В 0.1 таймаута запросов не было. В 0.2 каждый запрос к EDIS ограничен таймаутом профиля (по умолчанию 60 секунд, меняется в `ui`). Исключение — загрузка образа в `kvm_replace_disk`: многогигабайтный qcow2 за минуту не загрузится, поэтому у неё нет общего таймаута, а действуют только таймаут соединения (30 секунд) и таймаут простоя без данных (10 минут). Эти два таймаута действуют и на остальные запросы.

## Локальные файлы

`kvm_replace_disk` читает образ только из разрешённых каталогов: рабочий каталог сервера (если это не корень и не домашний каталог), временный каталог системы и каталоги `allow_path` профиля (добавляются в `ui`; на macOS — с одобрением). Образ в другом месте (например, `~/images`) нужно положить в разрешённый каталог или добавить каталог в профиль. Файл открывается один раз и сверяется с проверенным путём: если путь подменили символической ссылкой или другим файлом, ничего не отправляется. Содержимое читается потоково, а не целиком в память.

## Разрешения Claude Code

Новые имена инструментов меняют и имена инструментов в Claude Code: `mcp__edisglobal-com__kvm-power-state` становится `mcp__edisglobal-com__kvm_power_state`. Правила разрешений со старыми именами (в `permissions.allow`/`deny` файлов `settings.json`, в том числе запреты) больше ни с чем не совпадают: перепишите их по таблице выше. Правило на весь сервер (`mcp__edisglobal-com`) менять не нужно.

## Откат на 0.1.x

Версия 0.1 читает `profiles.toml` строго и не знает новых полей. Пока их нет, откат работает. Но `connect` записывает в профиль поле `client`, а `ui` 0.2 может записать `dynamic_toolsets`, `timeout`, `max_response_bytes` и `log_level`: с ними 0.1.x не прочитает файл и не запустится. Для отката удалите эти поля из `profiles.toml` (или профиль целиком и создайте его заново в `ui` 0.1). Учётные данные и одобренные права откат не затрагивает.

## Что осталось прежним

- Каталог настроек и формат `profiles.toml`: таблицы `[profiles.<имя>]` с `access` и `toolsets` читаются как есть. Новые поля (`dynamic_toolsets`, `timeout`, `max_response_bytes`, `log_level`, `client`) необязательны и появляются в файле, только когда заданы.
- Учётные данные: запись `credentials:<профиль>` сервиса `dev.filipov.edisglobal-com-mcp` в системном хранилище.
- Одобрение прав на macOS: запись сервиса `edisglobal-com-mcp.access` в Keychain. Права, одобренные в 0.1, действуют без повторного одобрения.
- Только чтение по умолчанию; инструменты выше уровня профиля не регистрируются; опасные операции требуют `confirm: true`.
- Запросы идут только к хостам снимка спецификации и к `api_host` сессии в домене `*.edisglobal.com`.
