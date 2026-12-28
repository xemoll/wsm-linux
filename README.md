# wsm-linux

Запускайте macOS в виртуальной машине на Linux и управляйте ею из терминала. Экран открывается в VNC-клиенте. Если включить SSH в гостевой системе, можно отправлять файлы и запускать приложения из меню Linux. Они откроются внутри macOS, не отдельными окнами на хосте.

**[Скачать 0.1.0 для Linux x86‑64](https://github.com/xemoll/wsm-linux/releases/latest/download/wsm-linux-0.1.0-x86_64-linux.tar.gz)** · [Контрольные суммы](https://github.com/xemoll/wsm-linux/releases/latest/download/SHA256SUMS) · [Все сборки](https://github.com/xemoll/wsm-linux/releases)

## Проверить свой компьютер

Скачайте архив и `SHA256SUMS` в пустую папку. В ней выполните:

```bash
archive=wsm-linux-0.1.0-x86_64-linux.tar.gz
awk -v file="$archive" '$2 == file' SHA256SUMS | sha256sum -c - &&
tar -xzf "$archive" && cd wsm-linux-0.1.0-x86_64-linux && ./wsm-linux doctor
```

Оставьте все четыре программы рядом. Установка в систему не нужна. Для панели выполните `./wsm-linux tui`: стрелки выбирают ВМ, `?` открывает справку, `q` выходит. Пустой список при первом запуске — это нормально.

Для запуска ВМ нужен Linux x86‑64 с доступом к `/dev/kvm`, QEMU от 8.2.2 и `qemu-img`. Для установки понадобятся `curl`, `dmg2img` и VNC-клиент, например TigerVNC. Если `doctor` показывает `fail`, сначала исправьте причину. Отсутствие ключа или прошивки может быть отмечено как `warn`, но без них macOS не запустится.

## Если есть SSD

По умолчанию диск ВМ лежит в домашнем каталоге. Если `/home` на HDD, а система на SSD, выберите папку на SSD **до первой установки**. Подставьте свой путь к доступной для записи папке и проверьте, что `doctor` показывает `ssd` или `nvme`:

```bash
export HAYATE_DATA_DIR="/mnt/ssd/wsm-linux"
./wsm-linux doctor
```

В новом терминале повторите `export` или передавайте `--data-dir /mnt/ssd/wsm-linux` каждой команде. Смена папки не переносит старые ВМ: чтобы снова увидеть их, верните прежний путь. Параметр `--disk-bus nvme` меняет только контроллер внутри гостя.

## Первая установка

В архиве нет macOS, прошивок и ключа Apple SMC. Используйте собственный `WSM_OSK` и соблюдайте условия лицензии Apple. [Как подготовить хост и пройти установку](docs/SETUP-MACOS.md).

Для **новой** ВМ с именем `macos` выполните в Bash:

```bash
./wsm-linux setup opencore
./wsm-linux setup recovery --product sonoma
./wsm-linux disk create macos --size 64G
./wsm-linux disk info macos
read -rs -p 'OSK: ' WSM_OSK; echo; export WSM_OSK
./wsm-linux up macos --profile shizuku --install --detach
./wsm-linux view macos
```

При обрыве загрузки повторите `setup recovery` с теми же параметрами. В выводе `disk info` строка `host storage` покажет, где лежит образ.

Если параллельно открыты браузер, чаты или редактор, начните с `shizuku`. В автоматическом режиме это до двух vCPU и 4 ГиБ памяти. Сколько получит ВМ прямо сейчас, покажет `./wsm-linux plan macos --profile shizuku --install` без запуска. Графика программная, без Metal.

После установки выключите гостя через меню macOS. Когда `./wsm-linux status macos` покажет, что ВМ остановлена, один раз выполните `./wsm-linux up macos --profile shizuku --detach`. Так следующий запуск не вернёт вас в установщик.

## Если ВМ уже есть

Данные Hayate переносить не нужно. В новом терминале снова задайте `WSM_OSK`. Для ВМ с сохранённым планом:

| Задача | Команда |
| --- | --- |
| Узнать имена ВМ | `./wsm-linux list` |
| Запустить или продолжить и открыть экран | `./wsm-linux view macos --start` |
| Посмотреть, что происходит | `./wsm-linux status macos --qmp` |
| Попросить гостя выключиться | `./wsm-linux shutdown macos` |

`shutdown` не ждёт выключения. Проверьте `status` перед работой с диском. `stop` завершает QEMU принудительно, и несохранённые изменения можно потерять.

[Команды, настройки и сборка](docs/REFERENCE.md) · [Клавиши панели](docs/TUI.md) · [Что измеряли](docs/PERFORMANCE.md) · [Лицензия](LICENSE) · [Сторонние компоненты](NOTICE)

Независимый проект, вдохновлённый [WSM](https://github.com/mxhm11cr/WSM) и [OSX-KVM](https://github.com/kholia/OSX-KVM).
