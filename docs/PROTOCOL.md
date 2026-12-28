# Протокол `hayated` (JSON-RPC по Unix-сокету)

`hayated` слушает Unix-доменный сокет (права `0600`, каталог `0700`):

1. `--socket PATH`;
2. иначе `$HAYATE_SOCKET`;
3. иначе `$XDG_RUNTIME_DIR/hayate/hayated.sock` (или `~/.local/share/hayate/hayated.sock`, если `XDG_RUNTIME_DIR` не задан).

Обмен — **по одной JSON-строке на сообщение** (newline-delimited JSON, UTF-8, максимум 4 MiB на строку; при превышении возвращается ошибка с `id: 0` и соединение закрывается). Соединение может обслуживать несколько запросов подряд. Каждое соединение обрабатывается отдельной задачей Tokio; операции `start`/`stop` сериализуются внутренним мьютексом.

## Запрос

```json
{"id": 1, "method": "start", "params": {"name": "macos"}}
```

- `id` — целое число (клиент `hayate`/`hayate-tui` нумерует с 1).
- `method` — строка, см. таблицу.
- `params` — объект (может отсутствовать или быть `null` — приравнивается к `{}`).

## Ответ

Успех:

```json
{"id": 1, "ok": true, "result": { ... }}
```

Ошибка:

```json
{"id": 1, "ok": false, "error": "human readable message"}
```

Поля `result`/`error` взаимоисключающие и отсутствуют, когда пусты. При невалидном JSON в запросе: `{"id":0,"ok":false,"error":"invalid request: ..."}`.

## Методы

| `method` | `params` | `result` |
|---|---|---|
| `ping` | — | `{"pong": true, "version": "0.1.0"}` |
| `status` | — | `{"pid": <pid>, "version": "0.1.0", "uptime_s": <sec>, "socket": "<path>", "vms": [VmSummary...]}` |
| `list_vms` | — | `{"vms": [VmSummary...]}` |
| `start` | `{"name": "<vm>"}` | `{"name","started":true,"engine_pid","qemu_pid","ssh_port","status":"running"}` |
| `stop` | `{"name": "<vm>"}` | `{"name","stopped":true,"already_stopped":<bool>,"forced":<bool>,"waited_ms":<u64>}` |
| `metrics` | `{"name": "<vm>"}` | `{"name","pid":<qemu_pid>,"running":<bool>,"metrics":<VmMetrics|null>}` |
| `logs` | `{"name","kind"?: "serial"\|"qemu"\|"runner"\|"events", "lines"?: <1..10000, по умолчанию 50>}` | `{"name","file":"<path>","lines":["...", ...]}` |
| `qmp` | `{"name","method"?: "status"\|"ping"\|"quit"}` | результат `hayate-engine qmp`: `{"ok":true,"roundtrip_us":<u64>,"status":{...}}` (или `return` для `quit`) |

Неизвестный метод → `ok:false`, `error: "unknown method '<m>' (supported: ping, status, list_vms, start, stop, metrics, logs, qmp)"`.

### Детали методов

**`start`**
- Проверяет имя VM, наличие `vms/<name>/plan.json` и состояние процессов. Если передан необязательный `vm_dir`, он должен совпадать с каталогом ВМ у демона.
- Запускает `hayate-engine run --plan vms/<name>/plan.json --locked-stdin` в отдельной сессии (`setsid`). Через stdin передаётся дескриптор блокировки; stdout/stderr дописываются в `runner.log`.
- Ждёт до 20 с состояния `running` с PID нового движка и работающего QEMU, соответствующими каталогу ВМ. Для планов с QMP движок читает приветствие, согласует `qmp_capabilities` и проверяет `query-status` (`running`, `prelaunch` или `paused`). Одного появления сокета недостаточно. Это не гарантирует загрузку гостевой ОС или готовность SSH. При ошибке запуска возвращает диагностику из `runner.log`. Завершения движка дожидается отдельный поток.

**`stop`**
- Читает `vm-state.json` и проверяет аргументы процессов через `/proc`. Мёртвый или повторно использованный другим процессом PID не получает сигнал. Если нет подходящих процессов → `already_stopped: true`, `forced: false`.
- Посылает `SIGTERM` живому движку и QEMU; ждёт до 12 с. По таймауту — `SIGKILL` обоим, `forced: true`, ожидание до 3 с. Если процессы всё ещё живы — ошибка.

**`metrics`** — `rss_kib`, `vsz_kib`, `threads`, `cpu_seconds`, `uptime_s` из `/proc/<qemu_pid>` (для живого QEMU), иначе `metrics: null`.

**`logs`** — читает последние `lines` строк файла (окно до 4 MiB с конца; при обрезке первая неполная строка отбрасывается). `kind` по умолчанию `serial`.

**`qmp`** — проверяет процесс QEMU и вызывает `hayate-engine qmp --socket vms/<name>/qmp.sock <method>` с таймаутом 3 с. Методы RPC: `status`, `ping`, `quit`. Команды CLI `pause`, `resume` и `shutdown` обращаются к QMP напрямую. `shutdown` подтверждает отправку `system_powerdown`, а не завершение работы гостя, и не вызывает `stop` по таймауту.

### Форматы вспомогательных объектов

`VmSummary` (элемент `vms`):

```json
{
  "name": "macos", "profile": "kaze",
  "stored_status": "running", "status": "running",
  "engine_pid": 1234, "qemu_pid": 1235, "alive": true,
  "vcpus": 6, "memory_mib": 8192, "ssh_port": 2222,
  "qmp": "/home/u/.local/share/hayate/vms/macos/qmp.sock",
  "vnc": "127.0.0.1:0",
  "started_at": 1797690000, "started_at_iso": "2026-...Z",
  "stopped_at": 0, "exit_code": null, "term_signal": null,
  "plan_ready": true, "state_present": true
}
```

`status` (эффективный) вычисляется по живости PID: `running`, `starting`, `stopped`, `crashed`, `stale`, `unknown`. VM только с `plan.json` (без `vm-state.json`) показываются как `status: "stopped"`, `stored_status: "unstarted"`, `state_present: false`.

`VmMetrics`:

```json
{"pid": 1235, "rss_kib": 123456, "vsz_kib": 987654, "threads": 14, "cpu_seconds": 12.34, "uptime_s": 45.6}
```

## Жизненный цикл демона

- При старте создаёт каталог сокета (`0700`), проверяет существующий сокет: если на нём отвечает другой `hayated` (`ping`), завершается с ошибкой; иначе удаляет устаревший файл и биндит новый, `chmod 0600`.
- Пишет в stderr: `hayated 0.1.0 listening on <path>`.
- По `SIGTERM`/`SIGINT`/Ctrl-C: прекращает приём, удаляет сокет, пишет `hayated: shutting down`, выходит с кодом 0.
- Работающие VM не убиваются при остановке демона.

## Пример (без CLI)

```bash
# запуск
hayated --socket /tmp/h.sock &

# запрос вручную
printf '{"id":1,"method":"ping"}\n' | socat - UNIX-CONNECT:/tmp/h.sock
# {"id":1,"ok":true,"result":{"pong":true,"version":"0.1.0"}}
```

Клиентская реализация — `crates/hayate-proto/src/rpc.rs` (`rpc::call`, `rpc::call_timeout`, `rpc::ping`); CLI использует её в `wsm-linux start`.
