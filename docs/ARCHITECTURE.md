# Архитектура wsm-linux

wsm-linux разделён на «горячий» C++23 движок и Rust-воркспейс вокруг него.

```
            ┌────────────────────────────── Rust ───────────────────────────────┐
 hayate CLI │ hayate-proto   конфиг, пути, состояние VM, JSON-RPC, обёртка над   │
 hayated    │                hayate-engine (std::process::Command)               │
 hayate-tui │ hayate-setup   macrecovery (порт), RSA-подписи chunklist, FAT32/   │
            │                OpenCore, OVMF, загрузка через curl                 │
            │ hayate-share   WebDAV-сервер для гостя (axum 0.7 / tokio)          │
            └───────────────────────────────┬───────────────────────────────────┘
                                            │ argv / JSON по stdout
            ┌───────────────────────────────▼───────────────────────────────────┐
            │ hayate-engine (C++23, без зависимостей)                           │
            │  probe   — /proc/cpuinfo, /proc/meminfo, KVM, QEMU, GPU, звук      │
            │  plan    — профиль, память/hugepages, диски, CPU-модель → argv    │
            │  run     — запуск QEMU, /proc-скан и sched_setaffinity, сигналы,  │
            │            state-файл, events.jsonl                               │
            │  qmp     — QMP-клиент (status/ping/quit/execute)                  │
            │  bench   — микробенчмарки probe/plan/json/argv                    │
            └───────────────────────────────────────────────────────────────────┘
```

## Почему два языка

- **C++23 (`engine/`)** — всё, что выполняется на каждом запуске и в цикле супервизора: чтение `/proc`, построение плана и QEMU-argv, JSON-вывод, QMP-клиент, сканирование потоков QEMU и `sched_setaffinity`. Никакого рантайма и GC, один статический бинарь `hayate-engine` (~0.5 MB).
- **Rust (`crates/`)** — всё, где важны безопасность работы с сетью, файлами и асинхронщиной: CLI, демон, WebDAV, SSH-хелперы, разбор чужих форматов (chunklist, DMG, FAT32). `serde`, `tokio`, `axum`, `ratatui`, `clap`.

Контракт между ними — только процессы и JSON: Rust вызывает `hayate-engine <cmd>`, читает JSON из stdout и проверяет exit code. Ошибки плана движок возвращает в поле `errors[]` (exit 0), CLI превращает их в код 1.

## Поток запуска (`wsm-linux up <name>`)

1. `hayate-cli/src/vm.rs::resolve_plan` собирает `PlanOptions` из флагов, `config.toml` и путей к ассетам; проверяет наличие диска, OpenCore, OVMF, при `--install` — `BaseSystem.img`. Для запуска (`for_run=true`) копирует `OVMF_VARS` в каталог VM (`hayate_setup::ensure_vars_copy`).
2. `hayate_proto::engine::plan(&opts)` вызывает `hayate-engine plan ... --json`.
3. Движок (`planner.cpp`) выбирает профиль (`kaze`/`hayate`/`shizuku`), топологию vCPU, память (`memory-backend-file` + hugepages при достаточном пуле, иначе анонимную), `cache`/`aio`/`disk-bus`/CPU-модель, affinity-правило (`vcpu`/`split`/`none`), добавляет `-qmp unix:<vm_dir>/qmp.sock,server=on,wait=off`, `-serial file:<vm_dir>/serial.log`, SSH hostfwd, VNC, аудио, OSK. Возвращает JSON с `argv`, `errors`, `warnings`, `affinity`, `qmp`, `vnc` и т. д.
   `probe.cpp` кэширует версию QEMU между запусками (`cache.cpp`, fingerprint бинаря в `$XDG_CACHE_HOME/hayate/qemu-version.json`) и запускает `qemu --version` напрямую через `run_capture_line()` (fork/execvp, таймаут, без shell). Команда `hayate-engine snapshot` отдаёт `{host, latency}` за один `probe_host()`, а `hayate-proto::engine::snapshot()` использует её в `report`/`optimize` с откатом на отдельные `probe`+`latency` для старых движков.
4. CLI атомарно пишет `vms/<name>/plan.json`.
5. Режим foreground: `hayate-engine run --plan plan.json --state vm-state.json --events events.jsonl` наследует терминал. Ctrl-C/SIGTERM движок получает сам, пересылает QEMU, ждёт завершения и пишет финальный state.
   Режим `--detach`: CLI запускает тот же `run` в новой сессии (`setsid`), stdout/stderr → `runner.log`, ждёт до 6 с появления живого PID в `vm-state.json` и печатает результат. Повторный запуск демоном (`wsm-linux start`) делает то же самое внутри `hayated`.

## Супервизор (`engine/src/runner.cpp`)

- Запускает QEMU с `argv` из плана (stdin = `/dev/null`, stderr → `qemu.log` при наличии).
- Устанавливает обработчики SIGINT/SIGTERM/SIGHUP; сигнал записывается в `events.jsonl` (`{"event":"signal","signal":15}`), QEMU получает SIGTERM, по таймауту — SIGKILL.
- Периодически сканирует `/proc/<qemu_pid>/task/*/{comm,status}`, ищет потоки `CPU n/KVM` и iothread-потоки и применяет `sched_setaffinity` по правилу из плана; изменения пишутся событиями `affinity`.
- Пишет `vm-state.json` (PID движка/QEMU, статус `running` → `stopped`/`crashed`, время старта/остановки, exit code/сигнал, `argv`, `qmp`, `vnc`, `ssh_port`, `vcpus`, `memory_mib`, `cpu_arg`).
- `hayate_proto::state::summarize_vm` вычисляет эффективный статус: `running`, `starting`, `stopped`, `crashed`, `stale` (PID в state мёртв, но статус был running), `unknown`; plan-only VM без state показываются как `stopped` (`stored_status: "unstarted"`).

## Rust-крейты

| Крейт | Ответственность |
|---|---|
| `hayate-proto` | `Config` (toml, `load/validate/to_toml/template`), пути (`$XDG_*`, `HAYATE_*` env, поиск `hayate-engine`), `VmState`/`VmSummary`/`VmMetrics` (чтение `/proc/<pid>`), обёртки `engine::{probe,plan,bench,qmp,run_engine_foreground,...}`, клиент/сервер JSON-RPC (`rpc.rs`). |
| `hayate-setup` | Порт `macrecovery`: сессия Apple, запрос образа, скачивание chunklist и DMG, проверка RSA-подписи chunklist встроенным публичным ключом Apple, побайтовая/по-чанковая верификация DMG; конвертация `dmg2img`; ассеты OpenCore/OVMF с закреплённого коммита OSX-KVM и проверкой размера; сборка `OpenCore.qcow2` из EFI-каталога (FAT32 через `fatfs`); `ensure_vars_copy`. |
| `hayate-share` | WebDAV: OPTIONS, PROPFIND (Depth 0/1, XML-ответ), GET/HEAD (потоково), PUT (потоково во временный файл + атомарный rename), MKCOL, DELETE, COPY/MOVE, LOCK/UNLOCK (in-memory, 3600 с); Basic-auth, read-only, защита от path traversal и выхода через symlink; axum 0.7, Tokio multi-thread. |
| `hayate-input` | Клавиатурная подсистема: 34 вкомпилированные раскладки, X11 keysym, `QKeyCode`, разбор аккордов/последовательностей, планирование ввода текста, VNC-трансляция, билдеры QMP/HMP и справочник macOS-сокращений. Без runtime-зависимостей от QEMU. |
| `hayate-cli` | `hayate`: разбор CLI (clap), диспетчер команд, `doctor`, `resolve_plan`, `plan --explain`, `plan-audit`, `up/start/stop/status/list/logs`, `disk`, `setup`, `tune`, `share`, SSH-хелперы, `keys`, `bench`, `config`. Интеграционные тесты запускают собранный бинарник в изолированной песочнице. |
| `hayated` | Фоновый супервизор: Unix-сокет 0600, newline-JSON RPC, методы `ping/status/list_vms/start/stop/metrics/logs/qmp`, graceful shutdown по SIGTERM/SIGINT, удаление сокета при выходе. |
| `hayate-tui` | Библиотека `hayate_tui` + тонкий бинарник `hayate-tui`: шесть вкладок (VMs, Monitor, Events, Logs, Share, Help), оверлеи, палитра команд, поиск/фильтр/сортировка, история и графики, действия start/stop/kill/delete/clone/view/ssh. Редьюсеры и рендереры тестируются без терминала, включая интеграционные кадры через `TestBackend`. |

## Модель процессов

- `wsm-linux up` (foreground): `hayate` → `hayate-engine plan` → `hayate-engine run` → `qemu-system-x86_64`.
- `wsm-linux up --detach`: `hayate` (завершается) → `hayate-engine run` в своей сессии (`setsid`) → QEMU. Движок — родитель QEMU и переживает закрытие терминала.
- `hayated`: демон не является родителем движков (`setsid`), только отслеживает их по `vm-state.json`; при остановке демона VM продолжают работать (`KillMode=process` в systemd-юните). `wsm-linux start`/`stop` идут через RPC; `wsm-linux stop` работает и без демона по PID из state.

## Файлы и безопасность

- Каталог данных (`$HAYATE_DATA_DIR`, по умолчанию `~/.local/share/hayate`) и каталог VM создаются с правами владельца; сокет демона и его каталог — `0700`/`0600`.
- `plan.json` пишется во временный файл и переименовывается (атомарно).
- QEMU слушает VNC только на `127.0.0.1` (по умолчанию `127.0.0.1:0` — случайный свободный порт), QMP — только Unix-сокет внутри каталога VM.
- Гостевые хелперы (`ssh`, `apps`, `open`, `clipboard`, `screenshot`) ходят на `127.0.0.1:<ssh_port>` с `StrictHostKeyChecking=accept-new` и отдельным `known_hosts` в каталоге VM; ключ по умолчанию генерируется в `assets/ssh/id_ed25519` (права `0600`).
- Внешние данные: Apple recovery (подпись chunklist проверяется ключом Apple), OpenCore/OVMF — фиксированный коммит OSX-KVM, проверка точного размера файлов.

## Тестовые стратегии

- C++: `engine/tests/engine_tests.cpp` (JSON-парсер/сериализатор, планировщик по профилям/память/hugepages/aio/cache/CPU, probe-инварианты, кэш версии QEMU и прямой захват вывода с таймаутом, QMP-клиент на фейковом Unix-сокете, утилиты).
- Rust: юнит-тесты в каждом крейте плюс интеграционные: `hayate-cli/tests/cli.rs` (чёрный ящик: реальный бинарник, изолированные `HAYATE_DATA_DIR`/`HAYATE_CONFIG`, JSON-контракты `keys`, `config`, `plan-audit`), `hayate-tui/tests/render.rs` (полные кадры ratatui `TestBackend`, навигация, help, палитра, confirm), proto: конфиг/валидация/state/rpc/units/history/events/plan_report; setup: chunklist/RSA/EFI/FAT; share: TCP- и WebDAV-тесты.
- C++: `engine/tests/engine_tests.cpp` не должен зависеть от состояния hugepages хоста: проверяется соответствие backend флагу `p.hugepages`; `hayate-keyboard-tests` — отдельный таргет.
- Качество: `scripts/check.sh` / `make gates` / CI выполняют проверку синхронности генерированных таблиц, `rustfmt`, `clippy -D warnings`, все Rust-тесты и `ctest`.
- E2E: `scripts/e2e.sh` — фейковый QEMU, проверка плана, detached-запуска, метрик, событий, остановки и RPC демона.

## Клавиатурная подсистема

- **Данные.** `scripts/gen-keyboard-data.py` извлекает 34 раскладки QEMU (`/usr/share/qemu/keymaps`), 2114 keysym из `/usr/include/X11/keysymdef.h` и 162 QKeyCode (аннотации evdev в раскладках + QAPI). Результат: `crates/hayate-input/data/{keymaps/*.map,keysyms.tsv,qcodes.tsv}`. `scripts/gen-rust-data.py` генерирует `keymap_data.rs`, `keysym_table.rs`, `keysym_consts.rs`, `layouts.rs`; `engine/src/qcodes.inc` строится из `qcodes.tsv`. Все таблицы вкомпилированы в бинарники.
- **`hayate-input`.** Чистый Rust-крейт без зависимостей от QEMU: `modifiers` (битовые маски ctrl/alt/shift/meta/altgr), `qcode` (новый тип `QKeyCode`, алиасы, evdev), `keysym` (константы `XK_*`, парсинг `0x...`/`UXXXX`/имён, Unicode-конверсия), `keymap` (`Keymap`, `LayoutDb` с `OnceLock`, разрешение locale/алиасов, fallback на `en-us`), `chord` (`KeyChord`, `KeySequence`, разбор `+`/`-` и одиночных символов), `type_text` (`TypePlan`, неподдерживаемые символы), `vnc` (keysym ↔ chord), `qmp` (JSON `send-key`/`input-send-event`/HMP), `shortcuts`.
- **CLI.** `wsm-linux keys {layouts,show,detect,type,send,keysym,shortcuts}` (`crates/hayate-cli/src/keyscmd.rs`). Раскладка выбирается по приоритету `--layout` → `keymap` из конфига → `LANG`/vconsole/keyboard → `en-us`. `type --vm` отправляет по одному `send-key` на штрих с `hold-time`; `send` — последовательность аккордов; `keysym` — X11 keysym в qcodes.
- **Движок.** `engine/src/keyboard.{hpp,cpp}` дублирует разбор аккордов, JSON-билдеры и HMP для автономного C++; `QmpClient::send_key_with_hold()` и `hayate-engine qmp send-key --hold-ms` используют эти функции. `engine/src/qcodes.inc` — список канонических qcode.
- **TUI.** `crates/hayate-tui/src/` разбит на `app`, `model`, `input`, `charts`, `data`, `actions`, `theme`, `ui/{mod,vms,monitor,events,logs,share,help,overlays}`. Команды обрабатываются чистыми редьюсерами (`handle_key`), поэтому клавиатурное поведение покрыто юнит-тестами без терминала. Подробности — `docs/KEYBOARD.md`, `docs/TUI.md`.

## Новые модули `hayate-proto`

- `units` — разбор и форматирование размеров, длительностей, процентов, портов, `hostfwd`, пагинация.
- `history` — кольцевой буфер `History<T>`, расчёт CPU-рейтов, RSS-перцентилей, наклона памяти и эвристики утечки.
- `events` — нормализация `events.jsonl`: `EventKind` с алиасами, `EventRow`, фильтры, статистика, `merge`.
- `plan_report` — извлечение `PlanFeatures` из `plan.json`/`argv`, подсказки с кодами (`no-kvm`, `cache-unsafe`, `hostfwd-exposed`, ...), diff планов и текстовый отчёт; используется в `wsm-linux plan --explain`, `wsm-linux plan-audit` и TUI (`PlanDetails`).
- `state.rs` дополнен `plan_hints()`: незапущенные VM получают профиль/vCPU/память/SSH-порт из `plan.json`, чтобы список и TUI показывали их до старта.

## Оптимизации и границы чтения

- Таблицы клавиатуры компилируются в статические массивы; разбор раскладки выполняется лениво один раз.
- TUI читает логи хвостом (≤512 KiB, ≤400 строк), события ограничены, host-пробы — раз в 5 с, история VM — 120 сэмплов.
- `hayate-proto::history` и `units` устраняют дублирование формул между CLI и TUI.
- C++ сборка: `-O3 -Wall -Wextra -Wpedantic`, опция `HAYATE_NATIVE` (`-march=native`), `HAYATE_ASAN`; тесты движка и клавиатуры регистрируются в CTest (`hayate-engine-tests`, `hayate-keyboard-tests`).

## Карта модулей Rust

| Крейт | Модуль | Ответственность |
|---|---|---|
| `hayate-proto` | `config` | конфигурация TOML, значения по умолчанию, валидация |
| | `paths` | XDG-каталоги, пути VM, переопределения `HAYATE_*` |
| | `engine` | запуск `hayate-engine plan/run`, QMP-обёртки, планирование |
| | `state` | `vm-state.json`, PID, метрики `/proc`, `plan_hints` |
| | `rpc` | JSON-line Unix RPC для `hayated` |
| | `units` | размеры, длительности, проценты, порты, `hostfwd` |
| | `history` | кольцевая история сэмплов и статистика |
| | `events` | разбор и фильтрация `events.jsonl` |
| | `plan_report` | признаки плана, подсказки, diff и отчёт |
| `hayate-input` | `modifiers` | битовые модификаторы и их имена |
| | `qcode` | `QKeyCode`, алиасы, evdev-коды |
| | `keysym` | X11 keysym, Unicode |
| | `keymap` | раскладки, `LayoutDb`, locale |
| | `chord` | `KeyChord`, `KeySequence` |
| | `type_text` | `TypePlan`, fallback и untypable |
| | `vnc` | keysym ↔ chord |
| | `qmp` | JSON-команды и HMP |
| | `shortcuts` | справочник macOS и TUI |
| `hayate-tui` | `app` | состояние, `handle_key`, действия |
| | `model` | вкладки, фильтры, палитра, команды |
| | `input` | строка ввода и прокрутка |
| | `charts` | спарклайны, бары, единицы, история |
| | `data` | пути, события, логи, share, планы |
| | `actions` | старт/стоп/клон/удаление/ssh/view |
| | `theme` | цвета и стили |
| | `ui/*` | отрисовка вкладок и оверлеев |
| `hayate-cli` | `keyscmd` | команды `wsm-linux keys ...` |
| | `memcmd` | QMP-команды, VNC, память |
| | `vm` | up/start/stop/status/logs/snapshot |
| | `doctor` | диагностика окружения |
| | `setupcmd` | recovery, OpenCore, OVMF |
| | `sharecmd` | WebDAV и передача файлов |

## Направления развития

- Хранить несколько планов и снапшотов на VM с атомарной сменой.
- Добавить инкрементальное чтение логов по inode/offset вместо хвостового окна.
- Расширить `events` и `history` до общих серий для CLI-графиков.
- Покрыть C++ клавиатурный модуль интеграцией с `qmp_cli` для `input-send-event`.
- Добавить в TUI редактирование конфигурации и запуск `wsm-linux keys type` в гостя.

## Обновлённая тестовая стратегия

- C++: `hayate-engine-tests` (JSON, планировщик, probe, QMP, memopt, scheduler) и `hayate-keyboard-tests` (алиасы, аккорды, JSON `send-key`/`input-send-event`, HMP, US-текст).
- `hayate-input`: 39 тестов (раскладки, locale, keysym, VNC, QMP-билдеры, типизация текста, сокращения).
- `hayate-proto`: 50 тестов (конфиг, state, rpc, units, history, events, plan_report, snapshot-парсер).
- `hayate-tui`: 105 модульных тестов + 5 интеграционных тестов рендеринга (`tests/render.rs`) + 3 процессных теста бинарника (`tests/cli.rs`: TTY-guard, `--help`/`--version`, ошибки аргументов).
- `hayate-cli`: юнит-тесты команд/ключей + 11 интеграционных тестов реального бинарника (`tests/cli.rs`).
- Полный гейт: `scripts/check.sh` (generated-check, fmt, clippy `-D warnings`, `cargo test --workspace --locked`, `ctest`); CI повторяет его.

## Сборка и проверка

```sh
# Полный гейт: generated-check, fmt, clippy -D warnings, Rust-тесты, C++ и ctest
scripts/check.sh
# или только Rust-часть
HAYATE_SKIP_ENGINE=1 scripts/check.sh
# проверка синхронности сгенерированных таблиц
python3 scripts/gen-rust-data.py --check

# C++ движок и клавиатурные тесты
cmake -S engine -B engine/build -DHAYATE_NATIVE=OFF
cmake --build engine/build -j4
ctest --test-dir engine/build --output-on-failure

# Дымовая проверка команд
cargo run -p hayate-cli -- keys layouts
cargo run -p hayate-cli -- keys type 'Hi!'
cargo run -p hayate-cli -- keys send 'cmd+space'
cargo run -p hayate-cli -- plan-audit plan.json --diff old.json
```
