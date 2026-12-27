# wsm-linux

Управление виртуальными машинами macOS на Linux x86-64 с KVM и QEMU. Движок на C++23 планирует запуск и распределение vCPU. CLI, терминальная панель и фоновый сервис написаны на Rust.

Самостоятельный проект, вдохновлённый [WSM](https://github.com/mxhm11cr/WSM) и OSX-KVM. В поставку не входят macOS и прошивки. См. [NOTICE](NOTICE).

## Что изменилось в 0.1.0

- Основная команда — `wsm-linux`. `make install` также устанавливает ссылку `hayate`. Папки данных и настроек, переменные `HAYATE_*`, имена вспомогательных программ и профилей остались прежними. Переносить ВМ не нужно.
- Панель не блокирует ввод при опросе хоста. Для запуска используйте `wsm-linux tui`.
- Файлы OVMF скачиваются параллельно. Для новых загрузок из закреплённой ревизии OSX-KVM проверяется SHA-256. Пользовательские образы и старый кэш OpenCore не сверяются с этой ревизией. Для обновления используйте `wsm-linux setup opencore --force` и `wsm-linux setup ovmf --force`.
- Recovery учитывает выбранный продукт и метаданные образа. Старый кэш без метки продукта потребует повторной загрузки. Чтобы сохранить несколько версий, укажите отдельные каталоги через `--out`.

## Как проверить готовый архив

Скачайте оба архива и `SHA256SUMS` в одну папку. Проверяйте суммы из доверенного источника. Распакуйте бинарную сборку и оставьте все четыре программы рядом:

```bash
sha256sum -c SHA256SUMS
tar -xzf wsm-linux-0.1.0-x86_64-linux.tar.gz
cd wsm-linux-0.1.0-x86_64-linux
./wsm-linux --version
./wsm-linux doctor
```

Если системные библиотеки несовместимы, соберите проект из `wsm-linux-0.1.0.tar.gz`. Проверка `doctor` может сообщить об отсутствии KVM, образов или утилит. Исправьте указанные проблемы до запуска ВМ.

## Возможности

| | Что даёт |
|---|---|
| **Горячий путь на C++23** | `probe → plan` — это один бинарь `hayate-engine` без рантайма Rust: `plan` ≈ **19 мкс**, сериализация плана в JSON ≈ **11 мкс**, копирование argv из 67 аргументов < **1 мкс** (замер на Ryzen 5 5600). |
| **Точная привязка vCPU** | Движок после старта QEMU обходит `/proc/<pid>/task`, находит потоки `CPU n/KVM` и iothread-потоки и закрепляет их через `sched_setaffinity` по профилю (`vcpu`, `split`, `none`). |
| **Профили под задачу** | `kaze` (баланс, по умолчанию), `hayate` (максимум: каждый vCPU + iothread на своё ядро, SMT), `shizuku` (экономичный: меньше vCPU и памяти). |
| **Память** | Автовыбор `memory-backend-file` с 2 MiB hugepages, если пул достаточен, иначе обычный анонимный `-m`; предупреждения и подсказки в `doctor`/`plan`. |
| **Диск и I/O** | `cache=none` + `aio=io_uring` на ≥ 1 GiB образах, автоматический откат на `io_uring` → `threads`, если ядро/контейнер не даёт `io_uring`; `unsafe`/`writeback` по выбору. |
| **CPU** | Готовая модель `Skylake-Client,-hle,-rtm,kvm=on,vendor=GenuineIntel,...` с флагами, нужными macOS, плюс режим `host`. |
| **Провижининг** | Скачивание recovery-образа Apple с проверкой RSA-подписи chunklist (порт OpenCorePkg `macrecovery`), OpenCore и OVMF — с закреплённого коммита OSX-KVM и проверкой размера. |
| **Управление** | Фоновый демон `hayated` (JSON-RPC по приватному Unix-сокету), CLI `wsm-linux` с `--json` на каждой команде, TUI-дашборд `hayate-tui`, `wsm-linux doctor` (15 проверок хоста с готовыми `fix`). |
| **Интеграция с гостем** | `wsm-linux share` (WebDAV: монтируется в Finder как `http://10.0.2.2:8080`), `ssh`, `apps`, `open`, `clipboard`, `screenshot`. |
| **Надёжность** | Атомарная запись `plan.json`, state-файл с PID, события в `events.jsonl`, корректная обработка SIGINT/SIGTERM, `wsm-linux stop` с SIGTERM → SIGKILL, откат на SIGKILL при таймауте. |
| **Проверяемость** | Юнит-тесты движка (C++), 303 теста Rust-воркспейса, сквозной `scripts/e2e.sh` с поддельным QEMU (план → запуск → метрики → остановка → демон), CI на GitHub Actions. |

## Состав репозитория

```
engine/                  C++23 движок hayate-engine (probe, plan, run, qmp, bench)
crates/hayate-proto/     конфиг, пути, состояние VM, обёртка над движком, JSON-RPC
crates/hayate-setup/     macrecovery (порт), chunklist RSA, FAT32/OpenCore, OVMF, curl
crates/hayate-share/     WebDAV-сервер (axum 0.7): PROPFIND, GET/HEAD/PUT, MKCOL, COPY/MOVE, LOCK
crates/hayate-cli/       бинарь wsm-linux: doctor, plan, up, start, stop, status, list, logs,
                         disk, setup, tune, share, ssh, apps, open, clipboard, screenshot,
                         bench, config
crates/hayated/          фоновый супервизор: JSON-RPC поверх Unix-сокета (0600)
crates/hayate-tui/       ratatui-дашборд (список VM, детали, метрики, s/x)
configs/                 config.example.toml, hayated.service, hayate-kvm.conf, sysctl
scripts/                 e2e.sh, install-deps-arch.sh
packaging/PKGBUILD       пакет для Arch/Omarchy
docs/                    ARCHITECTURE.md, PERFORMANCE.md, SETUP-MACOS.md, PROTOCOL.md
```

## Требования

- Linux x86_64 с KVM (`/dev/kvm`), CPU с SSE4.2 (AVX2 — для macOS Ventura+);
- **QEMU ≥ 8.2.2** (`qemu-system-x86_64`; в старых 7.x ряд аргументов macOS не принимается);
- `qemu-img`, `dmg2img`, `openssh`, `curl`, `python3` (для e2e);
- для сборки: CMake ≥ 3.20, компилятор с C++23 (GCC 13+ / Clang 17+), Rust stable, cargo;
- свободно ≥ 8 GiB RAM и ~64 GiB на диске;
- **NVIDIA GPU не ускоряет macOS** (нет современных драйверов): wsm-linux использует `vmware-svga` + VNC.

### Arch / Omarchy

```bash
bash scripts/install-deps-arch.sh
```

или вручную:

```bash
sudo pacman -S --needed base-devel cmake ninja rust qemu-full openssh curl python
```

Для конвертации Recovery отдельно установите `dmg2img`, если его нет в системе.

## Сборка и установка

```bash
make                 # C++ движок (Release, без -march=native) + cargo build --release --locked
make test            # ctest + cargo test --workspace
make e2e             # сквозной тест с поддельным QEMU (не требует настоящего QEMU/macOS)
make check           # test + clippy -D warnings + cargo fmt --check
sudo make install    # /usr/local/bin/{wsm-linux,hayate,hayated,hayate-tui,hayate-engine} + документация
make dist            # исходники, сборка x86-64 и SHA256SUMS в dist/
```

Пакет Arch: `make dist && cp dist/wsm-linux-0.1.0.tar.gz packaging/ && cd packaging && WSM_SOURCE_SHA256=$(awk 'NR == 1 {print $1}' ../dist/SHA256SUMS) makepkg -si` (PKGBUILD собирает движок с `-DHAYATE_NATIVE=OFF`).

## Перед запуском

В сборке нет ключа Apple SMC. Для новых планов задайте собственный `WSM_OSK` (64 байта без запятых) в окружении запускающего процесса. В Bash: `read -rs -p 'OSK: ' WSM_OSK; export WSM_OSK`. Для `wsm-linux start` переменная нужна самому `hayated`, а не только клиенту. Не отправляйте ключ, старые планы, журналы или снимки списка процессов в issues. Значение видно в аргументах работающего QEMU. Новые планы сохраняют только подстановку `${WSM_OSK}`.

`up --detach` подтверждает запуск процесса QEMU, а не готовность macOS. Если установка возвращается в Recovery при NVMe, попробуйте `--disk-bus sata` (по умолчанию AHCI). Не меняйте контроллер работающей ВМ. При сбое проверьте `wsm-linux logs macos --kind qemu` и `wsm-linux doctor`. Не используйте `--cache unsafe` для ценных данных.

## Быстрый старт

```bash
# 1. зависимости и сборка (см. выше)
bash scripts/install-deps-arch.sh && make && sudo make install

# 2. проверка хоста (покажет, что чинить)
wsm-linux doctor

# 3. включить KVM ignore_msrs=1 (обязательно на AMD) и, по желанию, пул hugepages
sudo wsm-linux tune --apply
sudo wsm-linux tune --apply --hugepages 8192
# если tune сообщил, что ignore_msrs ещё не активен — перезагрузитесь

# 4. ассеты: OpenCore (+ OVMF, если edk2-ovmf не установлен) и восстановительный образ
wsm-linux setup opencore
wsm-linux setup recovery --product sonoma

# 5. диск и запуск установщика macOS (VNC-адрес печатается в логе/QMP)
wsm-linux disk create macos --size 64G
wsm-linux up macos --install

# 6. после установки macOS — обычная загрузка
wsm-linux up macos
```

Пошаговая установка macOS внутри гостя (Remote Login, авторизация SSH-ключа, VNC, WebDAV, хелперы) — в [docs/SETUP-MACOS.md](docs/SETUP-MACOS.md).

Установка демона (необязательно):

```bash
mkdir -p ~/.config/systemd/user
cp /usr/local/share/systemd/user/hayated.service ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now hayated
wsm-linux start macos    # старт через демон (план должен быть создан хотя бы одним `wsm-linux up`)
```

## Профили

| Профиль | vCPU | Память | Привязка | Когда |
|---|---|---|---|---|
| `kaze` (疾風, ветер) | все физические ядра | 8 GiB | vCPU по ядрам, SMT-потоки эмуляции | по умолчанию, баланс |
| `hayate` (疾風, шквал) | все потоки | 8 GiB | каждый vCPU и iothread на отдельный поток | максимум производительности |
| `shizuku` (雫, капля) | 4 | 4 GiB | компактная | ноутбук / занятый десктоп |

## Команды CLI

Все команды поддерживают глобальный `--json` (машиночитаемый вывод). Флаги `plan`/`up`: `--profile --cpus --memory --install --disk --opencore --ovmf-code --ovmf-vars --base-system --qemu-bin --gpu --vnc --ssh-port --audio-on --audio-off --hugepages --no-hugepages --cache --aio --disk-bus --cpu-model --osk --extra-arg`.

| Команда | Назначение |
|---|---|
| `wsm-linux doctor` | 15 проверок хоста (CPU/KVM/ignore_msrs/QEMU/OVMF/OpenCore/память/диск/GPU/звук), код 1 при `fail` |
| `wsm-linux plan [name] [флаги] [--explain]` | план запуска: QEMU argv, топология, привязка, предупреждения; `--explain` добавляет подсказки оптимизации/безопасности; `--json` |
| `wsm-linux plan-audit <plan.json> [--diff old.json]` | аудит сохранённого `plan.json` (фичи, подсказки, сравнение с базовым планом) без запуска движка; `--json` |
| `wsm-linux up <name> [флаги] [--detach]` | создать план и загрузить VM (в foreground с обработкой Ctrl-C, либо detached) |
| `wsm-linux start <name>` / `stop <name> [--timeout 15]` | старт/остановка через `hayated` (stop работает и без демона, по PID из state) |
| `wsm-linux status [name] [--qmp]` | состояние, RSS/потоки/CPU-время QEMU, живой QMP-статус; без имени — список |
| `wsm-linux list` | таблица VM |
| `wsm-linux logs <name> [--kind serial\|qemu\|runner\|events] [-n N] [-f]` | хвост логов |
| `wsm-linux disk create <name> [--size 64G] [--force]` / `resize <name> <size>` / `info <name>` | qcow2-диски (`resize` не даёт растить работающую VM) |
| `wsm-linux setup verify [--dir DIR]` | без сети проверить подпись `.chunklist` и каждый блок `.dmg`; не проверяет сконвертированный `.img` |
| `wsm-linux setup recovery [--product sonoma] [--out DIR] [--no-convert] [--force]` | скачать recovery + проверить chunklist, сконвертировать в `BaseSystem.img` |
| `wsm-linux setup opencore [--from-file FILE\|--from-efi DIR\|--from-url URL] [--skip-ovmf] [--force]` | OpenCore.qcow2 (+ OVMF) |
| `wsm-linux setup ovmf [--force]` | только OVMF |
| `wsm-linux tune [--apply] [--hugepages MiB]` | показать/применить `ignore_msrs=1` и пул hugepages |
| `wsm-linux share [ROOT] [--bind ADDR] [--port PORT] [--read-only] [--user U --password P]` | WebDAV-шаринг папки хоста гостю (`http://10.0.2.2:<port>/`) |
| `wsm-linux ssh <name> [-- команда...]` / `apps` / `open` / `clipboard get\|set` / `screenshot -o file.png` | управление гостем по SSH |
| `wsm-linux bench [--iterations N]` | микробенчмарки движка |
| `wsm-linux config show\|path\|init [--force]` | конфигурация и пути |

Примеры JSON-вывода: `wsm-linux doctor --json` → `{ready, summary:{ok,warn,fail,info,total}, checks:[{id,title,status,detail,fix?}]}`; `wsm-linux plan demo --json` → объект плана с `argv`, `qmp`, `vnc`, `affinity`, `errors`, `warnings`; `wsm-linux status --json` → массив или `{vm, metrics, qmp, qmp_error}`.

Коды возврата: `0` — успех; `1` — ошибка выполнения, ошибки плана (`errors` непусты) или `doctor` с `fail`, либо `status --qmp` при недоступном QMP.

## Переменные окружения

| Переменная | Значение |
|---|---|
| `HAYATE_CONFIG` | путь к `config.toml` (по умолчанию `$XDG_CONFIG_HOME/hayate/config.toml`) |
| `HAYATE_CONFIG_DIR` | каталог конфигурации |
| `HAYATE_DATA_DIR` | каталог данных (по умолчанию `$XDG_DATA_HOME/hayate`) |
| `HAYATE_RUNTIME_DIR` | runtime-каталог (сокет демона) |
| `HAYATE_SOCKET` | путь к сокету `hayated` |
| `HAYATE_ASSETS` | каталог ассетов (по умолчанию `<data>/assets`) |
| `HAYATE_ENGINE` | путь к бинарю `hayate-engine` |
| `HAYATE_PROBE_CACHE` | каталог кэша проб движка (по умолчанию `$XDG_CACHE_HOME/hayate`) |
| `HAYATE_NO_PROBE_CACHE` | `1` — отключить кэш версии QEMU (каждый probe запускает `qemu --version`) |

## Файлы на диске

```
$XDG_DATA_HOME/hayate/                 (или ~/.local/share/hayate)
├── assets/
│   ├── opencore/OpenCore.qcow2
│   ├── ovmf/OVMF_CODE_4M.fd, OVMF_VARS-1920x1080.fd
│   ├── recovery/RecoveryImage-*.dmg, *.chunklist, BaseSystem.img
│   └── ssh/id_ed25519(.pub)           SSH-ключ для хелперов
└── vms/<name>/
    ├── disk.qcow2
    ├── plan.json                      план запуска
    ├── vm-state.json                  состояние (PID движка/QEMU, статус, метрики)
    ├── events.jsonl                   события движка (started, signal, exited, affinity)
    ├── serial.log, qemu.log, runner.log
    ├── OVMF_VARS.fd                   копия vars для этой VM
    ├── known_hosts
    └── qmp.sock, qmp.sock.*           QMP-сокеты
$XDG_RUNTIME_DIR/hayate/hayated.sock   сокет демона (0600)
$XDG_CACHE_HOME/hayate/qemu-version.json  кэш версии QEMU (fingerprint бинаря)
```

## Клавиатура и TUI

Клавиатурная подсистема вынесена в отдельный крейт `hayate-input`: 34 раскладки QEMU, 2114 X11 keysym, 162 QKeyCode, разбор аккордов (`cmd+shift+4`, `ctrl-alt-delete`), планирование ввода текста по раскладке, трансляция VNC keysym ↔ qcode и готовые QMP/HMP команды.

```sh
wsm-linux keys layouts                                   # список раскладок
wsm-linux keys detect                                    # определить по locale
wsm-linux keys show --layout ru --keysyms --limit 16     # показать раскладку
wsm-linux keys type 'Привет' --layout ru                 # план ввода текста
wsm-linux keys type 'Hi!' --vm macos                     # отправить в VM через QMP
wsm-linux keys send 'cmd+space, cmd+shift+3' --vm macos  # последовательность аккордов
wsm-linux keys keysym XK_BackSpace XK_Return --vm macos  # keysym → qcode → QMP
wsm-linux keys shortcuts spotlight                       # шпаргалка macOS
```

`hayate-engine qmp --socket <qmp.sock> send-key --keys shift,h --hold-ms 12` поддерживает `--hold-ms` (0..1000). В C++ движке добавлены `keyboard.hpp/cpp` (разбор аккордов, JSON `send-key`/`input-send-event`, HMP, US-раскладка для текста) и тесты `hayate-keyboard-tests`. Подробности — в [docs/KEYBOARD.md](docs/KEYBOARD.md).

TUI (`hayate-tui`) разделён на переиспользуемую библиотеку `hayate_tui` (`app`, `model`, `input`, `charts`, `data`, `actions`, `theme`, `ui/*`, `lib.rs`) и тонкий бинарник (`main.rs` — только цикл событий). Шесть вкладок: VMs, Monitor, Events, Logs, Share, Help. Глобальные клавиши: `1`–`6`, `Tab`/`Shift-Tab`, `?`, `:`, `/`, `f`, `o`, `Space`, `r`, `e`, `m`, `l`, `s`, `x`, `K`, `c`, `d`, `v`, `p`, `q`; на VMs — `j`/`k`/стрелки, `g`/`G`/Home/End, PgUp/PgDn, Enter; в Logs — `[`/`]` для смены файла; в Events — `a` для смены области. Полный справочник — в [docs/TUI.md](docs/TUI.md).

## Качество и проверки

Единый локальный гейт — `scripts/check.sh` (он же `make gates`); CI в `.github/workflows/ci.yml` повторяет те же шаги:

1. `python3 scripts/gen-rust-data.py --check` — сгенерированные клавиатурные таблицы совпадают с исходными данными (двухступенчатый конвейер: `gen-keyboard-data.py` извлекает данные QEMU/X11 → `gen-rust-data.py` компилирует статические таблицы; `layouts.rs` принадлежит только второму скрипту).
2. `cargo fmt --all -- --check` — форматирование всего воркспейса.
3. `cargo clippy --workspace --all-targets --locked -- -D warnings` — ноль предупреждений (включая сгенерированные таблицы).
4. `cargo test --workspace --locked --no-fail-fast` — юнит- и интеграционные тесты: `hayate-cli/tests/cli.rs` запускает настоящий бинарник в изолированной песочнице, `hayate-tui/tests/render.rs` рендерит кадры через ratatui `TestBackend` без TTY.
5. `cmake` + `ctest` — C++23 движок и клавиатурные тесты; тесты планировщика не зависят от наличия hugepages на хосте.

## Ограничения и честность проверки

- Реальная загрузка macOS не проверялась; проверено: юнит-тесты движка и Rust (включая 34 раскладки и клавиатурные команды), e2e с поддельным QEMU (запуск/остановка `hayate-engine run`, события, состояние, метрики, демон). Для настоящего macOS нужен QEMU ≥ 8.2.2 на хосте.
- `hayate-tui` собирается и проходит модульные и интеграционные тесты рендеринга (через `TestBackend`, без TTY) + 3 процессных теста бинарника (non-TTY guard, `--help`/`--version`, ошибки аргументов); требуется терминал не меньше 60×16, при закрытии TTY или сигналах TERM/INT/HUP терминал корректно восстанавливается.
- `wsm-linux plan-audit` и `wsm-linux plan --explain` работают офлайн с `plan.json`; `wsm-linux keys` при ошибке в `--layout` завершается с кодом 1 и подсказкой, а не молча подставляет `en-us`. Закрытый stdout в пайпах завершает CLI штатно (SIGPIPE), без panic.
- WebDAV-сервер проверен интеграционными тестами (включая блокировки и path traversal); блокировки хранятся в памяти, без ETag/Range.
- NVIDIA GPU: аппаратного ускорения графики macOS нет, используется `vmware-svga` + VNC.
- `ignore_msrs=1` на AMD обязателен; после `wsm-linux tune --apply` может понадобиться перезагрузка.

## Документация

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — архитектура C++ движка и Rust-крейтов
- [docs/KEYBOARD.md](docs/KEYBOARD.md) — раскладки, аккорды, `wsm-linux keys`, QMP/HMP, C++ API
- [docs/TUI.md](docs/TUI.md) — вкладки, клавиши, диалоги, палитра команд TUI
- [docs/OPTIMIZATION.md](docs/OPTIMIZATION.md) — оптимизации движка, истории, событий и TUI
- [docs/PERFORMANCE.md](docs/PERFORMANCE.md) — бенчмарки и приёмы оптимизации
- [docs/SETUP-MACOS.md](docs/SETUP-MACOS.md) — установка macOS и интеграция с гостем
- [docs/PROTOCOL.md](docs/PROTOCOL.md) — JSON-RPC `hayated`

## Лицензия

Apache-2.0. Сторонние компоненты и атрибуция — в [NOTICE](NOTICE).
