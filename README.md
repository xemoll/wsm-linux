# wsm-linux

Управление виртуальными машинами macOS на Linux x86-64 с KVM и QEMU. Движок на C++23 планирует запуск и распределение vCPU. CLI, терминальная панель и фоновый сервис написаны на Rust.

Самостоятельный проект, вдохновлённый [WSM](https://github.com/mxhm11cr/WSM) и OSX-KVM. В поставку не входят macOS и прошивки. См. [NOTICE](NOTICE).

## Что изменилось в 0.1.0

**Версия в `main` остаётся 0.1.0.** Новые функции есть в сборках из `main`. Ранее опубликованные архивы и тег `v0.1.0` не заменялись.

- Основная команда — `wsm-linux`. `make install` также устанавливает ссылку `hayate`. Папки данных и настроек, переменные `HAYATE_*`, имена вспомогательных программ и профилей остались прежними. Переносить ВМ не нужно.
- В `wsm-linux tui` нажмите `A` для поиска приложений, `Enter` для запуска или `F2` для создания ярлыка в меню Linux. Запуск ВМ, копирование диска и запросы к гостю выполняются в фоне.
- `P` и `R` приостанавливают и возобновляют исполнение ВМ без перезагрузки. `Space` останавливает только обновление данных интерфейса.
- `V` открывает рабочий стол с запуском или возобновлением ВМ. `S` запрашивает выключение у гостя. Завершение QEMU (`x`, `K`) и удаление ВМ (`d`) требуют явного подтверждения клавишей `y`.
- `wsm-linux start` работает и без демона. Клонирование и изменения дисков требуют остановленной ВМ. Перед отправкой сигнала проверяется, что PID всё ещё принадлежит выбранной ВМ.
- Файлы OVMF скачиваются параллельно. Для новых загрузок из закреплённой ревизии OSX-KVM проверяется SHA-256. Пользовательские образы и старый кэш OpenCore не сверяются с этой ревизией. Для обновления используйте `wsm-linux setup opencore --force` и `wsm-linux setup ovmf --force`.
- Если загрузка Recovery оборвётся, повторите ту же команду: проверенные блоки сохраняются. Используйте разные каталоги `--out` для разных версий macOS.

## Как проверить готовый архив

Для свежей сборки войдите в GitHub, откройте [CI для main](https://github.com/xemoll/wsm-linux/actions/workflows/ci.yml?query=branch%3Amain+is%3Asuccess) и выберите последний успешный запуск. В разделе **Artifacts** скачайте `wsm-linux-x86_64-<хеш коммита>` и распакуйте ZIP. Если срок хранения истёк, [соберите проект из исходников](#сборка-и-установка).

В папке с обоими архивами и `SHA256SUMS` проверьте контрольные суммы, распакуйте бинарную сборку и оставьте все четыре программы рядом:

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
| **Планирование на C++23** | `hayate-engine` собирает сведения о хосте и строит план QEMU. Измерить время планирования на своём компьютере можно через `wsm-linux bench`. |
| **Привязка vCPU** | Движок распределяет vCPU по физическим ядрам. Профиль `hayate` дополнительно выделяет доступные потоки для эмулятора и ввода-вывода. |
| **Память** | Автовыбор `memory-backend-file` с 2 MiB hugepages, если пул достаточен, иначе обычный анонимный `-m`; предупреждения и подсказки в `doctor`/`plan`. |
| **Диск и I/O** | По умолчанию `cache=writeback` и `aio=threads`. Для других режимов используйте `--cache` и `--aio`. Не используйте `unsafe` для ценных данных. |
| **CPU** | Готовая модель `Skylake-Client,-hle,-rtm,kvm=on,vendor=GenuineIntel,...` с флагами, нужными macOS, плюс режим `host`. |
| **Провижининг** | Скачивание recovery-образа Apple с проверкой RSA-подписи chunklist (порт OpenCorePkg `macrecovery`), OpenCore и OVMF — с закреплённого коммита OSX-KVM и проверкой SHA-256 при загрузке. |
| **Управление** | CLI `wsm-linux`, TUI `hayate-tui`, диагностика `doctor`, необязательный демон `hayated` с приватным Unix-сокетом. |
| **Интеграция с гостем** | Рабочий стол по VNC, SSH, поиск приложений, XDG-ярлыки, буфер обмена, снимки экрана, передача файлов и WebDAV. |
| **Надёжность** | Атомарная запись плана и состояние в `vm-state.json`, журнал `events.jsonl`, блокировка запуска и обслуживания диска. `shutdown` запрашивает выключение гостя без принудительной остановки. |
| **Проверяемость** | Юнит-тесты движка (C++), тесты Rust-воркспейса, сквозной `scripts/e2e.sh` с поддельным QEMU (план → запуск → метрики → остановка → демон), CI на GitHub Actions. |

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
- для гостя с 8 GiB RAM планировщик рассчитывает на 10 GiB доступной памяти хоста; предусмотрите место под диск ВМ, прошивку и Recovery;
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

В сборке нет ключа Apple SMC. Для новых планов задайте собственный `WSM_OSK` (64 байта без запятых) в окружении запускающего процесса. В Bash: `read -rs -p 'OSK: ' WSM_OSK; export WSM_OSK`. Для `up`, автономного `start` и запуска из TUI переменная нужна в окружении программы. Если `start` использует запущенный `hayated`, она нужна в окружении демона. Ярлыки не содержат ключ: оболочка рабочего стола не обязательно наследует переменные вашего терминала. Не отправляйте ключ, старые планы, журналы или снимки списка процессов в issues. Значение видно в аргументах работающего QEMU. Новые планы сохраняют только подстановку `${WSM_OSK}`.

`up --detach` подтверждает запуск процесса QEMU, а не готовность macOS. Если установка возвращается в Recovery при NVMe, попробуйте `--disk-bus sata` (по умолчанию AHCI). Не меняйте контроллер работающей ВМ. При сбое проверьте `wsm-linux logs macos --kind qemu` и `wsm-linux doctor`. Не используйте `--cache unsafe` для ценных данных.

## Быстрый старт

```bash
# 1. зависимости и сборка (см. выше)
bash scripts/install-deps-arch.sh && make && sudo make install

# 2. проверка хоста (покажет, что чинить)
wsm-linux doctor

# 3. посмотреть рекомендуемые настройки хоста без изменения системы
wsm-linux tune
# если doctor указывает проблему с ignore_msrs, см. docs/SETUP-MACOS.md

# 4. ассеты: OpenCore (+ OVMF, если edk2-ovmf не установлен) и восстановительный образ
wsm-linux setup opencore
wsm-linux setup recovery --product sonoma

# 5. создать новый диск, запустить установщик и открыть окно VNC
wsm-linux disk create macos --size 64G
wsm-linux up macos --install --detach
wsm-linux view macos

# 6. после установки и выключения гостя — обычная загрузка без Recovery
wsm-linux up macos --detach
wsm-linux view macos
```

Пошаговая установка macOS внутри гостя (Remote Login, авторизация SSH-ключа, VNC, WebDAV, хелперы) — в [docs/SETUP-MACOS.md](docs/SETUP-MACOS.md).

### Повседневная работа

Если обычный план уже сохранён, `wsm-linux view macos --start` откроет рабочий стол одной командой. Выключенная ВМ запустится, приостановленная продолжит работу. Нужны VNC в плане и клиент, например TigerVNC. SSH для этого не требуется. Без `--start` команда не меняет состояние ВМ.

После настройки Remote Login и SSH-ключа в госте:

```bash
wsm-linux apps macos --search terminal      # включая системные утилиты
wsm-linux apps macos --user-only            # /Applications и ~/Applications
wsm-linux open macos --start --wait 120 --view "TextEdit"
wsm-linux desktop export macos --app Safari
wsm-linux transfer push macos ~/Downloads/Example.dmg --open
wsm-linux pause macos
wsm-linux status macos --qmp
wsm-linux resume macos
```

Для выключения используйте меню macOS или `wsm-linux shutdown macos`. Команда отправляет запрос ACPI, а не ждёт завершения работы. Проверьте окно гостя и `wsm-linux status macos`. Команда `stop` и `Ctrl-C` при запуске в терминале завершают QEMU: несохранённые данные можно потерять.

`open --start` запускает сохранённый план или продолжает приостановленную ВМ и ждёт SSH. `--view` открывает весь рабочий стол гостя при использовании VNC, не отдельное окно приложения. `transfer push` передаёт обычный файл в `~/Downloads` гостя без перезаписи. `--open` открывает только `.dmg`, `.pkg` или `.app.zip`; установку подтверждаете вы.

**Необязательный демон.** Если требуется запуск через RPC, настройте окружение сервиса. Команду `start` выполняйте для выключенной ВМ с сохранённым планом.

```bash
mkdir -p ~/.config/systemd/user
cp /usr/local/share/systemd/user/hayated.service ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now hayated
wsm-linux start macos    # старт через демон (план должен быть создан хотя бы одним `wsm-linux up`)
```

## Профили

| Профиль | vCPU | Память | Привязка | Когда |
|---|---|---|---|---|
| `kaze` | по одному на физическое ядро | до 8 GiB | только vCPU | по умолчанию |
| `hayate` | как `kaze`, без SMT по возможности оставляет ядро хосту | до 8 GiB | vCPU и служебные потоки | длительные нагрузки |
| `shizuku` | до 2 | до 4 GiB | только vCPU | экономия ресурсов |

В таблице указаны автоматические значения без `--cpus` и `--memory`. При создании плана движок оставляет 2 GiB доступной памяти хосту. Если свободной памяти мало, закройте лишние программы и пересоздайте план через `up`: `start` повторяет сохранённые параметры.

## Команды CLI

Для машиночитаемого вывода используйте `--json` (не для интерактивных режимов). Флаги `plan`/`up`: `--profile --cpus --memory --install --disk --opencore --ovmf-code --ovmf-vars --base-system --qemu-bin --gpu --vnc --ssh-port --audio-on --audio-off --hugepages --no-hugepages --cache --aio --disk-bus --cpu-model --osk --extra-arg`.

| Команда | Назначение |
|---|---|
| `wsm-linux doctor` | Проверки хоста (CPU/KVM/ignore_msrs/QEMU/OVMF/OpenCore/память/диск/GPU/звук), код 1 при `fail` |
| `wsm-linux plan [name] [флаги] [--explain]` | план запуска: QEMU argv, топология, привязка, предупреждения; `--explain` добавляет подсказки оптимизации/безопасности; `--json` |
| `wsm-linux plan-audit <plan.json> [--diff old.json]` | аудит сохранённого `plan.json` (фичи, подсказки, сравнение с базовым планом) без запуска движка; `--json` |
| `wsm-linux up <name> [флаги] [--detach]` | создать план и загрузить VM (в foreground с обработкой Ctrl-C, либо detached) |
| `wsm-linux start <name>` | запуск сохранённого плана через `hayated` или локально, если сервис не запущен |
| `wsm-linux shutdown <name>` | запрос выключения гостевой ОС без перехода к принудительной остановке |
| `wsm-linux stop <name> [--timeout 15]` | завершение QEMU через SIGTERM, после таймаута — SIGKILL |
| `wsm-linux pause <name>` / `resume <name>` | пауза и продолжение через QMP; память остаётся выделенной |
| `wsm-linux view <name> [--start] [--size 1280x720] [--fullscreen]` | открыть экран гостя, при желании запустить или возобновить ВМ; для TigerVNC можно задать размер окна |
| `wsm-linux install status <name> [--sample-s 3]` / `install guide <name>` | оценка роста файла QCOW2, не процент установки macOS; памятка по настройке |
| `wsm-linux status [name] [--qmp]` | состояние, RSS/потоки/CPU-время QEMU, живой QMP-статус; без имени — список |
| `wsm-linux list` | таблица VM |
| `wsm-linux logs <name> [--kind serial\|qemu\|runner\|events] [-n N] [-f]` | хвост логов |
| `wsm-linux disk create <name> [--size 64G] [--force]` / `resize <name> --size +8G` / `info <name>` / `compact <name>` | управление локальным диском qcow2; `--force` заменяет диск и его содержимое |
| `wsm-linux snapshot <name> list` / `create <tag>` / `restore <tag>` / `delete <tag>` | внутренние снимки qcow2; восстановление отменяет последующие изменения диска |
| `wsm-linux setup verify [--dir DIR]` | без сети проверить подпись `.chunklist` и каждый блок `.dmg`; не проверяет сконвертированный `.img` |
| `wsm-linux setup recovery [--product sonoma] [--out DIR] [--no-convert] [--force]` | скачать recovery + проверить chunklist, сконвертировать в `BaseSystem.img` |
| `wsm-linux setup opencore [--from-file FILE\|--from-efi DIR\|--from-url URL] [--skip-ovmf] [--force]` | OpenCore.qcow2 (+ OVMF) |
| `wsm-linux setup ovmf [--force]` | только OVMF |
| `wsm-linux tune [--apply] [--hugepages MiB]` | показать/применить `ignore_msrs=1` и пул hugepages |
| `wsm-linux share [ROOT] [--bind ADDR] [--port PORT] [--read-only] [--user U --password P]` | WebDAV-шаринг папки хоста гостю (`http://10.0.2.2:<port>/`) |
| `wsm-linux ssh <name> [-- команда...]` / `apps <name>` / `open <name> <app>` / `clipboard <name> get\|set` / `screenshot <name> -o file.png` | управление гостем по SSH |
| `wsm-linux bench [--iterations N]` | микробенчмарки движка |
| `wsm-linux config show\|path\|init [--force]` | конфигурация и пути |

Перед изменением диска или снимков остановите ВМ. Команды `disk` и `snapshot` управляют только файлом `disk.qcow2` в каталоге этой ВМ. Если сохранённый план использует другой путь (`up --disk`), команды откажутся от операции. `install status`, `watch` и `report` учитывают диск из плана.

В `wsm-linux doctor --json` поле `ready` означает отсутствие критических ошибок хоста. `boot_prerequisites_met` дополнительно требует настроенного OSK, OVMF и OpenCore. `install_media_present` показывает наличие непустого образа установки. Ни одно из этих полей не подтверждает загрузку macOS.

Примеры JSON-вывода: `wsm-linux plan demo --json` → объект плана с `argv`, `qmp`, `vnc`, `affinity`, `errors`, `warnings`; `wsm-linux status --json` → массив или `{vm, metrics, qmp, qmp_error}`.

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

В `wsm-linux tui` выберите ВМ стрелками. `s` — запуск, `S` — запрос выключения, `v` — подключение к VNC, `V` — рабочий стол с автозапуском, `p` — интерактивный SSH, `A` — приложения, `P`/`R` — пауза и продолжение ВМ, `?` — справка. Полный справочник — в [docs/TUI.md](docs/TUI.md).

## Качество и проверки

Единый локальный гейт — `scripts/check.sh` (он же `make gates`); CI в `.github/workflows/ci.yml` повторяет те же шаги:

1. `python3 scripts/gen-rust-data.py --check` — сгенерированные клавиатурные таблицы совпадают с исходными данными (двухступенчатый конвейер: `gen-keyboard-data.py` извлекает данные QEMU/X11 → `gen-rust-data.py` компилирует статические таблицы; `layouts.rs` принадлежит только второму скрипту).
2. `cargo fmt --all -- --check` — форматирование всего воркспейса.
3. `cargo clippy --workspace --all-targets --locked -- -D warnings` — ноль предупреждений (включая сгенерированные таблицы).
4. `cargo test --workspace --locked --no-fail-fast` — юнит- и интеграционные тесты: `hayate-cli/tests/cli.rs` запускает настоящий бинарник в изолированной песочнице, `hayate-tui/tests/render.rs` рендерит кадры через ratatui `TestBackend` без TTY.
5. `cmake` + `ctest` — C++23 движок и клавиатурные тесты; тесты планировщика не зависят от наличия hugepages на хосте.

## Ограничения и честность проверки

- На Linux проверены загрузка и верификация Sonoma Recovery, конвертация в IMG, управление пустой QEMU с KVM и подключение TigerVNC. Тесты гостевых команд используют подставной SSH. Установка и загрузка настоящей macOS, Xcode и Simulator не проверялись.
- `hayate-tui` собирается и проходит модульные и интеграционные тесты рендеринга (через `TestBackend`, без TTY) и процессные тесты бинарника (non-TTY guard, `--help`/`--version`, ошибки аргументов); требуется терминал не меньше 60×16, при закрытии TTY или сигналах TERM/INT/HUP терминал корректно восстанавливается.
- `wsm-linux plan-audit` и `wsm-linux plan --explain` работают офлайн с `plan.json`; `wsm-linux keys` при ошибке в `--layout` завершается с кодом 1 и подсказкой, а не молча подставляет `en-us`. Закрытый stdout в пайпах завершает CLI штатно (SIGPIPE), без panic.
- WebDAV-сервер проверен интеграционными тестами (включая блокировки и path traversal); блокировки хранятся в памяти, без ETag/Range.
- Нет обещаний аппаратного ускорения Metal, отдельных окон приложений или фиксированной частоты кадров. Скорость загрузки зависит от сети и серверов источника.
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
