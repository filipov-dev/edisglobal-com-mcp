# edisglobal-com-mcp

MCP-сервер и CLI для кабинета хостинга [EDIS Global](https://www.edisglobal.com). Даёт Claude Code, Codex и другим MCP-клиентам управлять аккаунтом: питание и ISO VPS, переустановка ОС, трафик-пул, VNC, reverse DNS, webhooks, услуги и каталог заказов, баланс.

- **Инструменты генерируются при сборке** из снимка спецификации (`crates/edisglobal-com-api/spec/`), составленного из публичной документации EDIS (docs.edisglobal.com, OpenAPI): каждая функция кабинета становится инструментом только с записью в дополнении — с набором, уровнем доступа и описанием для агента.
- **Только чтение по умолчанию.** Уровень доступа профиля — `read`, `write` или `destructive`; write- и destructive-инструменты регистрируются только на соответствующем уровне. На macOS права сверх чтения действуют только после одобрения владельцем (Touch ID или пароль).
- **Профили и учётные данные — только в TUI.** Первый запуск `edisglobal-com-mcp ui` создаёт профиль: email, пароль (скрытый ввод), проверка входа реальным auth-запросом и уровень доступа. Пароль хранится только в системном хранилище (macOS Keychain, Secret Service в Linux, Credential Manager в Windows); ни переменные окружения, ни `.env`, ни конфигурация клиента его не содержат. CLI-команд для записи учётных данных и уровня нет.
- **Опасные операции требуют подтверждения в вызове.** Переустановка ОС, удаление PTR-записей, удаление webhook, заказ, апгрейд и отмена VPS выполняются только с `confirm: true` в аргументах: без него ничего не отправляется. У EDIS нет песочницы: денежные операции создают реальные заказы и счета.

## Установка

До первого релиза — сборка из исходников:

```sh
cargo install --path crates/edisglobal-com-mcp
```

## Быстрый старт

1. Включите API-доступ в клиентском портале EDIS (требуется хотя бы одна активная VPS на аккаунте).
2. Создайте профиль и введите учётные данные кабинета:

```sh
edisglobal-com-mcp ui
```

3. Поднимите уровень доступа, если агенту нужны операции с VPS (по умолчанию — только чтение). На macOS приложение попросит Touch ID или пароль.
4. Добавьте сервер в конфигурацию MCP-клиента:

```json
{
  "mcpServers": {
    "edisglobal-com": {
      "command": "edisglobal-com-mcp",
      "args": ["serve", "--profile", "default"]
    }
  }
}
```

Для отдельного агента создайте свой профиль (`edisglobal-com-mcp ui`) и укажите его в `--profile` — у каждого профиля свои учётные данные и свой уровень доступа.

## Уровни доступа

| Уровень | Что видно агенту |
|---|---|
| `read` (по умолчанию) | Состояние VPS, образы и ISO, детали, трафик, PTR, услуги, каталог заказов, баланс |
| `write` | Плюс питание, монтирование ISO, конфигурация, auto-hydration, VNC, webhooks, запись PTR |
| `destructive` | Плюс переустановка ОС, удаление PTR и webhook, заказ/апгрейд/отмена VPS — каждое действие с `confirm: true` |

Уровень меняется только в `edisglobal-com-mcp ui`. На macOS расширение прав проходит через одобрение владельца; без одобрения сервер работает на чтение с предупреждением в stderr.

## Инструменты

Кабинет — три сущности: сервер аутентификации (сессии), Management API (управление VPS) и Order API (каталог и заказы). Имена инструментов образованы от функций снимка с точкой, заменённой на дефис; в вызовах принимаются оба написания. Состав соответствует текущему снимку спецификации:

| Инструмент | Набор | Уровень | Что делает |
|---|---|---|---|
| `kvm-power-state` | `power` | read | Состояние питания VPS |
| `kvm-power-on` | `power` | write | Включить VPS |
| `kvm-power-off` | `power` | write | Выключить VPS |
| `kvm-reset` | `power` | write | Жёсткий сброс (cold boot) |
| `kvm-soft-reset` | `power` | write | Мягкая перезагрузка |
| `kvm-images` | `install` | read | Список образов автоустановки ОС |
| `kvm-isos` | `install` | read | Список ISO |
| `kvm-reinstall` | `install` | destructive, `confirm` | Переустановить ОС (затирает все данные) |
| `kvm-replace-disk` | `install` | destructive, `confirm` | Заменить диск VPS загруженным qcow2 |
| `kvm-mount-iso` | `install` | write | Смонтировать ISO |
| `kvm-unmount-iso` | `install` | write | Отмонтировать ISO |
| `kvm-download-iso` | `install` | write | Добавить свой ISO по URL |
| `kvm-config-get` | `vps` | read | Конфигурация железа VPS |
| `kvm-config-set` | `vps` | write | Сохранить конфигурацию |
| `kvm-screenshot` | `vps` | read | Скриншот консоли VPS |
| `kvm-details` | `vps` | read | Краткие детали VPS |
| `kvm-all-details` | `vps` | read | Полные детали VPS |
| `kvm-traffic` | `vps` | read | Трафик VPS |
| `kvm-cpu-usage` | `vps` | read | Загрузка CPU |
| `kvm-mount-details` | `vps` | read | Смонтированный ISO |
| `kvm-pool-traffic` | `traffic` | read | Размер глобального трафик-пула |
| `kvm-refill-log` | `traffic` | read | Журнал пополнений пула |
| `kvm-autohydration-status` | `traffic` | read | Статус auto-hydration |
| `kvm-autohydration-enable` | `traffic` | write | Включить auto-hydration |
| `kvm-autohydration-disable` | `traffic` | write | Выключить auto-hydration |
| `kvm-pool-assign` | `traffic` | write | Выделить трафик из пула |
| `kvm-vnc-status` | `settings` | read | Статус VNC |
| `kvm-vnc-enable` | `settings` | write | Включить VNC с паролем |
| `kvm-vnc-disable` | `settings` | write | Выключить VNC |
| `kvm-vnc-keyboard` | `settings` | write | Раскладка клавиатуры VNC |
| `ptr-get` | `dns` | read | PTR-записи |
| `ptr-set` | `dns` | write | Записать PTR |
| `ptr-delete` | `dns` | destructive, `confirm` | Удалить PTR |
| `hooks-get` | `settings` | read | Webhooks VPS |
| `hooks-set` | `settings` | write | Webhook порога трафика |
| `hooks-delete` | `settings` | destructive, `confirm` | Удалить webhook |
| `order-services` | `order` | read | Услуги аккаунта с `kvm_id` |
| `order-locations` | `order` | read | Локации VPS |
| `order-products` | `order` | read | Тарифы локации |
| `order-billingcycles` | `order` | read | Биллинг-циклы |
| `order-paymentmethods` | `order` | read | Способы оплаты |
| `order-balance` | `order` | read | Баланс аккаунта |
| `lg-ping` | `looking-glass` | read | ICMP-пинг с узла Looking Glass |
| `lg-port` | `looking-glass` | read | Проверка TCP-порта с узла |
| `lg-probes` | `looking-glass` | read | MTR и traceroute с узла |
| `lg-location` | `looking-glass` | read | Информация об узле |
| `lg-locations` | `looking-glass` | read | Каталог узлов Looking Glass |
| `lg-client` | `looking-glass` | read | Публичный IP, видимый узлу |
| `order-serviceid` | `order` | read | Service id по kvm_id |
| `order-kvmid` | `order` | read | kvm_id по service id |
| `order-create` | `order` | destructive, `confirm` | Заказ VPS (реальный заказ и счёт) |
| `order-upgrade` | `order` | destructive, `confirm` | Апгрейд тарифа |
| `order-cancel` | `order` | destructive, `confirm` | Отмена услуги |
| `order-ip-change` | `order` | destructive, `confirm` | Смена стандартного IP услуги |

Наборы (`toolsets`) фильтруют список инструментов, если в профиле указаны. Инструменты `kvm-*` и `ptr-*` принимают `kvm_id` — идентификатор VPS из `order-services`: по нему сервер сам открывает сессию и подставляет подпись; хост Management API клиент берёт из ответа auth и проверяет домен. Инструменты `order-*` учётных данных не принимают — сервер подставляет их из профиля сам. Аргументы `ip` у `ptr-*` — JSON: массив для чтения и удаления, объект `{ip: hostname}` для записи.

## Безопасность

- Один профиль — один аккаунт EDIS. Email и пароль — только в системном хранилище; команд, печатающих их, не существует, из переменных окружения и аргументов они не читаются.
- Пароль уходит только POST-формой auth на сервер аутентификации; подписи сессий и учётные данные вырезаются из текстов ошибок. Сессии кэшируются по `kvm_id` и обновляются автоматически по истечении `valid_until`.
- Запросы идут только к документированным хостам EDIS (`session.edisglobal.com`, `order.edisglobal.com`) и к `api_host` из ответа auth в домене `*.edisglobal.com`; произвольные хосты и пути отклоняются без запроса.
- stdout занят протоколом MCP: логи и диагностика — только в stderr.

## Сборка и проверки

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Тесты не обращаются к настоящему кабинету EDIS и не трогают системное хранилище: API эмулируется поддельным HTTP-сервером, учётные данные — реализацией в памяти.
