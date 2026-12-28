# Справочник wsm-linux 0.1.0

[На главную](../README.md) · [Установка macOS](SETUP-MACOS.md) · [Панель](TUI.md) · [Архитектура](ARCHITECTURE.md) · [JSON-RPC](PROTOCOL.md)

В примерах `wsm-linux` установлен в `PATH`. Из распакованного архива запускайте `./wsm-linux`. Настройки и виртуальные машины по-прежнему хранятся в каталогах `hayate`.

## Перед запуском

В сборке нет ключа Apple SMC. Для новых планов задайте собственный `WSM_OSK` (64 байта без запятых) в окружении запускающего процесса. В Bash: `read -rs -p 'OSK: ' WSM_OSK; export WSM_OSK`. Для `up`, автономного `start` и запуска из TUI переменная нужна в окружении программы. Если `start` использует запущенный `hayated`, она нужна в окружении демона. Ярлыки не содержат ключ: оболочка рабочего стола не обязательно наследует переменные вашего терминала. Не отправляйте ключ, старые планы, журналы или снимки списка процессов в issues. Значение видно в аргументах работающего QEMU. Новые планы сохраняют только подстановку `${WSM_OSK}`.

`up --detach` ждёт ответа QEMU по QMP, а не загрузки macOS. Если установка возвращается в Recovery при NVMe, попробуйте `--disk-bus sata` (по умолчанию AHCI). Не меняйте контроллер работающей ВМ. При сбое проверьте `wsm-linux logs macos --kind qemu` и `wsm-linux doctor`. Не используйте `--cache unsafe` для ценных данных.

## Повседневная работа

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
| `kaze` | по числу доступных ядер с учётом резерва | до 8 GiB | только vCPU | по умолчанию |
| `hayate` | как `kaze`, без SMT по возможности оставляет хотя бы одно ядро | до 8 GiB | vCPU и служебные потоки | длительные нагрузки |
| `shizuku` | до 2 | до 4 GiB | только vCPU | экономия ресурсов |

При `cpus = 0` движок считает доступные процессу физические ядра. Из 4–7 ядер одно не назначается vCPU, из 8 и более — два. Если процессы часто ждут CPU (PSI `some avg10` от 20%) и остаётся хотя бы четыре vCPU, движок убирает ещё один. Например, на шести ядрах без квоты `kaze` выберет пять vCPU в простое и четыре при высокой нагрузке. Явное `--cpus` отменяет резерв, но не лимит доступных ядер и `cpu.max` в cgroup v2. Это не изоляция ядер от Linux.

При `memory_mib = 0` движок учитывает доступную память и запас до `memory.max` и `memory.high` в cgroup v2, включая родительские группы. Из обычной памяти оставляет Linux от 2 до 4 ГиБ в зависимости от объёма ОЗУ и ещё 1 ГиБ, если системе уже приходится ждать память (PSI `some avg10` от 1%). Размер гостя округляется вниз с шагом 256 МиБ. С явным `--memory` действует минимальный резерв 2 ГиБ и жёсткий лимит `memory.max`. Для заранее выделенных hugepages нужен свободный пул и минимум 2 ГиБ обычной памяти.

Если на хосте уже есть пул страниц по 2 МиБ, автоматический `shizuku` использует его, только когда в нём доступны все 4 ГиБ. Тогда обычная память остаётся приложениям. Движок учитывает занятые и зарезервированные страницы и лимит `hugetlb.2MB.max`. Он не расширяет пул. С `--no-hugepages` ВМ всегда использует обычную память.

`plan` показывает расчёт без запуска. `up` создаёт новый план для выключенной ВМ: повторите нужные параметры, включая нестандартный путь к диску. `start` не меняет размер ВМ, но проверяет, хватит ли памяти сейчас. При отказе освободите память или создайте меньший план. Уже запущенная ВМ не уменьшается, если вы открываете другие программы.

## Диск на хосте и в госте

`doctor` проверяет каталог ВМ. `disk info macos` показывает накопитель под локальным образом, а `plan macos --disk /путь/к/образу.qcow2` — под указанным файлом. В JSON смотрите `storage.kind`, `storage.available_bytes` и `storage.read_only`. Контроллер гостя выбирается отдельно. Для новой ВМ на SSD задайте `HAYATE_DATA_DIR` до загрузки прошивок и создания диска. У демона должен быть тот же каталог.

При `cache = "auto"` используется `writeback`. При `aio = "auto"` на SSD и NVMe движок проверяет поддержку `io_uring` системным QEMU. На HDD, при неизвестном типе диска или неудачной проверке используется `threads`. Если при повторном запуске `io_uring` больше недоступен, движок переключается на `threads` только на этот запуск. Чтобы принудительно выбрать потоки, создайте план с `--aio threads`. В `shizuku` поток диска VirtIO не тратит CPU на активное ожидание.

## Команды CLI

Для машиночитаемого вывода используйте `--json` (не для интерактивных режимов). Флаги `plan`/`up`: `--profile --cpus --memory --install --disk --opencore --ovmf-code --ovmf-vars --base-system --qemu-bin --gpu --display --resolution --keymap --mouse --vnc --ssh-port --audio-on --audio-off --audio-device --audio-backend --hugepages --no-hugepages --cache --aio --disk-bus --cpu-model --extra-arg`.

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

`disk compact` создаёт временную копию рядом с оригиналом. Сначала сделайте резервную копию и оставьте свободное место. Команда проверяет структуру qcow2, логический размер и содержимое (`qemu-img compare`). Если копия занимает столько же блоков или больше, оригинал остаётся на месте, а в JSON возвращается `"compacted": false`. На SSD запускать сжатие регулярно не нужно.

Сжимать можно только самостоятельные незашифрованные qcow2 без внутренних снимков, постоянных битовых карт изменений, внешнего файла данных и базового образа.

`setup`, `disk compact` и копирование при клонировании работают с пониженным приоритетом CPU. Приоритет самой ВМ не меняется. WebDAV и Transfer принимают файлы потоком. Длинные серии нулей в загружаемых образах могут занимать меньше места на файловых системах с поддержкой разреженных файлов. При обрыве передачи незавершённая копия не заменяет готовый файл.

В `wsm-linux doctor --json` поле `ready` означает отсутствие критических ошибок хоста. `boot_prerequisites_met` дополнительно требует настроенного OSK, OVMF и OpenCore. `install_media_present` показывает наличие непустого образа установки. Ни одно из этих полей не подтверждает загрузку macOS.

Примеры JSON-вывода: `wsm-linux plan demo --json` → объект плана с `argv`, `qmp`, `vnc`, `affinity`, `errors`, `warnings`; `wsm-linux status --json` → массив или `{vm, metrics, qmp, qmp_error}`.

Коды возврата: `0` — успех; `1` — ошибка выполнения, ошибки плана (`errors` непусты) или `doctor` с `fail`, либо `status --qmp` при недоступном QMP.

Дополнительные команды: `memory`, `latency`, `diag`, `report`, `watch`, `netdiag`, `qmp`, `preset`, `optimize`, `autotune`. Параметры: `wsm-linux <команда> --help`.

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
│   ├── recovery/BaseSystem.dmg, BaseSystem.chunklist, BaseSystem.img
│   └── ssh/id_ed25519(.pub)           SSH-ключ для хелперов
├── transfer/                          файлы для передачи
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

`hayate-engine qmp --socket <qmp.sock> send-key --keys shift,h --hold-ms 12` поддерживает `--hold-ms` (0..1000). В C++ движке добавлены `keyboard.hpp/cpp` (разбор аккордов, JSON `send-key`/`input-send-event`, HMP, US-раскладка для текста) и тесты `hayate-keyboard-tests`. Подробности — в [docs/KEYBOARD.md](KEYBOARD.md).

В `wsm-linux tui` выберите ВМ стрелками. `s` — запуск, `S` — запрос выключения, `v` — подключение к VNC, `V` — рабочий стол с автозапуском, `p` — интерактивный SSH, `A` — приложения, `P`/`R` — пауза и продолжение ВМ, `?` — справка. Полный справочник — в [docs/TUI.md](TUI.md).

## Сборка и установка

Нужны CMake 3.20+, компилятор C++23, Rust stable с Cargo и GNU Make. Python 3 нужен для проверок. На Arch / Omarchy можно установить зависимости командой `bash scripts/install-deps-arch.sh` из корня исходников. Для конвертации Recovery дополнительно понадобится `dmg2img`, для VNC — клиент.

```bash
make                 # C++ движок (Release, без -march=native) + cargo build --release --locked
make test            # ctest + cargo test --workspace
make e2e             # сквозной тест с поддельным QEMU (не требует настоящего QEMU/macOS)
make check           # test + clippy -D warnings + cargo fmt --check
make install PREFIX="$HOME/.local"  # добавьте ~/.local/bin в PATH
make dist            # исходники, сборка x86-64 и SHA256SUMS в dist/
```

Пакет Arch: `make dist && cp dist/wsm-linux-0.1.0.tar.gz packaging/ && cd packaging && WSM_SOURCE_SHA256=$(awk 'NR == 1 {print $1}' ../dist/SHA256SUMS) makepkg -si` (PKGBUILD собирает движок с `-DHAYATE_NATIVE=OFF`).

По умолчанию сборка и тесты выполняют по одной задаче. Если памяти достаточно, можно ускорить сборку: `make NPROC=2`. Полная проверка: `bash scripts/check.sh` или `JOBS=2 bash scripts/check.sh`.

Без `PREFIX` установка идёт в `/usr/local` и обычно требует прав администратора. Для старых скриптов устанавливается ссылка `hayate`.

[Оптимизация](OPTIMIZATION.md) · [Замеры](PERFORMANCE.md) · [Структура проекта](ARCHITECTURE.md)
