# Установка macOS и работа с гостем

Команды выполняются на хосте Linux, если явно не указано иное. Для готового архива используйте `./wsm-linux` вместо `wsm-linux`. Для запуска нужен [собственный ключ Apple SMC](REFERENCE.md#перед-запуском). Не публикуйте его, логи или снимки списка процессов.

## 0. Что нужно на хосте

- KVM с аппаратной виртуализацией (SVM на AMD / VT-x на Intel), пользователь в группе `kvm`;
- **QEMU ≥ 8.2.2** (`qemu-system-x86_64`), `qemu-img`, `dmg2img`, `openssh`, `curl`;
- доступная ОЗУ для гостя и Linux. С автоматическим размером обычной памяти [резерв хоста](REFERENCE.md#профили) составляет 2–4 ГиБ, при нехватке памяти — ещё 1 ГиБ. Оставьте место на диске под рост образа, Recovery и прошивки;
- для просмотра рабочего стола через VNC нужен клиент, например TigerVNC;
- на AMD — `ignore_msrs=1` (см. шаг 1). Без него macOS на AMD обычно паниковала/перезагружалась на старте.

[Готовый архив](../README.md) не требует сборки. Для [сборки из исходников](REFERENCE.md#сборка-и-установка) нужны дополнительные инструменты.

Если домашний каталог на HDD, а новая ВМ должна лежать на SSD, сначала задайте `export HAYATE_DATA_DIR=/mnt/ssd/wsm-linux`, заменив путь на свой. Убедитесь, что раздел смонтирован, а каталог доступен для записи. Используйте тот же путь во всех терминалах и в окружении демона. Старые диски автоматически не переносятся.

Запустите `wsm-linux doctor`. Исправьте `fail` и прочитайте `warn`: отсутствие ключа, прошивки или образа может помешать запуску, даже если сама проверка прошла. `wsm-linux tune` без `--apply` только показывает настройки.

## 1. Настройка ядра (`ignore_msrs`, hugepages)

Эти команды меняют настройки всего хоста, а не одной ВМ. Не выполняйте их без необходимости. Если `ignore_msrs` уже активен, пропустите настройку. Резервировать hugepages для первого запуска не нужно.

```bash
sudo wsm-linux tune --apply                 # /etc/modprobe.d/hayate-kvm.conf + /sys/.../ignore_msrs=1
```

- `wsm-linux tune --apply` пишет `options kvm ignore_msrs=1 report_ignored_msrs=0` в `/etc/modprobe.d/hayate-kvm.conf` и пытается применить параметр на лету. Если в выводе есть «ignore_msrs is not active yet» — **перезагрузитесь**.
- Необязательный `--hugepages N` задаёт **общий** размер пула в МиБ, а не прибавку. Укажите положительное чётное число. При размере страницы, отличном от 2 МиБ, или если после расширения пула Linux останется меньше 4 ГиБ доступной памяти, команда откажется менять настройки. Пул сохраняется в `/etc/sysctl.d/90-hayate-hugepages.conf`. Даже при выключенной ВМ эта память недоступна обычным приложениям.
- Проверка: `wsm-linux doctor` → `KVM ignore_msrs [ OK ]`; `wsm-linux plan macos` покажет `memory backend file (2M hugepages)`.

## 2. Ассеты: OpenCore, OVMF, восстановительный образ

```bash
wsm-linux setup opencore          # OpenCore.qcow2 + OVMF (если edk2-ovmf не установлен)
wsm-linux setup recovery --product sonoma   # macOS 14 Sonoma; список продуктов при ошибке
```

- `setup opencore` скачивает с закреплённого коммита OSX-KVM `OpenCore.qcow2`, `OVMF_CODE_4M.fd`, `OVMF_VARS-1920x1080.fd` в `~/.local/share/hayate/assets/` и проверяет SHA-256 загруженных файлов. Альтернативы: `--from-file FILE` (готовый qcow2), `--from-efi DIR` (собрать OpenCore.qcow2 из EFI-каталога), `--from-url URL`, `--skip-ovmf`.
- `setup recovery --product sonoma` обращается к сервису восстановления Apple, скачивает chunklist и DMG, проверяет RSA-подпись chunklist и целостность DMG, затем конвертирует DMG в `BaseSystem.img` через `dmg2img`. Образ переиспользуется при совпадении версии и метаданных файла. Для старого кэша без метки продукта понадобится повторная загрузка (`--force` — перекачать, `--no-convert` — оставить только DMG). Доступные продукты: см. строку ошибки при неверном `--product` (sonoma, ventura, monterey, big-sur и др.).
- При обрыве повторите команду с теми же `--product` и `--out`. После проверки подписанного манифеста программа сверит блоки скрытого файла `.wsm-recovery-*.part` и отбросит незавершённый или повреждённый хвост. Если сервер не поддерживает докачку, загрузка начнётся заново. `--force` обходит готовый кеш, но сохраняет проверенные частичные данные.
- `wsm-linux setup verify` сверяет подпись и содержимое DMG без сети, не проверяет IMG. Для своего каталога укажите `--dir`. Готовый IMG переиспользуется по метаданным, а не после повторной проверки содержимого.
- `wsm-linux doctor --json`: `ready` — нет критических проблем хоста; `boot_prerequisites_met` дополнительно учитывает OSK, OVMF и OpenCore; `install_media_present` — найден непустой установочный образ. Конкретный диск и параметры проверяйте через `wsm-linux plan macos --install` после создания диска.
- Если ВМ будут на другом диске, укажите `wsm-linux --data-dir /путь/к/данным doctor`. Свободное место проверяется на разделе каталога `vms` или его ближайшего существующего родителя, без создания каталогов. Для внешнего диска, заданного отдельно через `--disk`, проверяйте место на его разделе.

## 3. Диск и установка

```bash
wsm-linux disk create macos --size 64G
wsm-linux disk info macos
wsm-linux plan macos --install
wsm-linux up macos --install --detach
wsm-linux view macos
```

- `--install` добавляет в план `BaseSystem.img` (`-drive ...`), чтобы загрузиться в установщик macOS. `--size` принимает `G/M/T` (64G), `GiB` и т. п.
- По умолчанию QEMU использует `127.0.0.1:0`: дисплей 0, TCP-порт 5900. Дисплей 1 — порт 5901. `wsm-linux view macos` переводит номер дисплея в порт автоматически. Для локального графического окна вместо VNC укажите `--display gtk` или `--display sdl` при запуске.
- Если кажется, что установка зависла, проверьте экран гостя, `wsm-linux status macos --qmp` и `wsm-linux logs macos --kind qemu`. `wsm-linux install status macos --sample-s 5` измеряет рост файла QCOW2. Это не состояние установщика: нулевой рост не доказывает зависание, а оценка времени не учитывает перезагрузки.
- В окне VNC (OpenCore boot picker) выберите установщик macOS. Разметка диска в «Дисковой утилите»: `disk.qcow2` отображается как SATA-диск; создайте APFS-том/раздел и установите macOS.
- После установки штатно выключите macOS и запустите ВМ без `--install`. Это обновит `plan.json`, который в дальнейшем используют `start` и ярлыки:

```bash
wsm-linux up macos --detach
wsm-linux view macos
```

Для следующих запусков: `wsm-linux view macos --start --size 1280x720`. Команда использует сохранённый план или снимает ВМ с паузы и открывает VNC-клиент без ожидания SSH. Работает и до настройки Remote Login. Если в плане всё ещё указан установщик, сначала обновите план обычным запуском без `--install`. Без `--start` команда только подключается к уже запущенной ВМ.

Если установщик не видит диск или загрузка циклится — проверьте `ignore_msrs=1`, QEMU ≥ 8.2.2 и профиль `kaze`/`shizuku` (меньше vCPU). Для отладки: `wsm-linux logs macos --kind qemu -n 100`, `wsm-linux up macos --vnc 127.0.0.1:1`.

## 4. Первый запуск внутри macOS

1. Пройдите настройку macOS (язык, аккаунт; Apple ID необязателен).
2. Включите **Remote Login** (SSH): «Системные настройки → Основные → Общий доступ → Удалённый вход» (или `sudo systemsetup -setremotelogin on`).
3. Разрешите вход по ключу. Публичный ключ хоста:

```bash
cat ~/.local/share/hayate/assets/ssh/id_ed25519.pub
```

   (ключ создаётся при первом вызове `wsm-linux ssh`/хелперов; если вы задали `ssh.identity` в `config.toml` — используйте его `.pub`). Внутри macOS добавьте строку в `~/.ssh/authorized_keys` (или «Системные настройки → Общий доступ → Удалённый вход → ключи»):

```bash
# внутри macOS
mkdir -p ~/.ssh && chmod 700 ~/.ssh
echo 'ssh-ed25519 AAAA... hayate' >> ~/.ssh/authorized_keys
chmod 600 ~/.ssh/authorized_keys
```

4. В разделе `[ssh]` файла `config.toml` замените `user = "hayate"` на имя пользователя macOS. Параметр `port = 22` в этом разделе задаёт порт SSH внутри гостя, а `ssh_port = 2222` в начале файла — порт хоста. По умолчанию QEMU перенаправляет `127.0.0.1:2222 → guest:22`. После смены портов остановите ВМ и заново выполните `wsm-linux up macos --detach`: `start` использует сохранённый план.

Проверка:

```bash
wsm-linux ssh macos -- uname -a
wsm-linux apps macos
wsm-linux open macos Safari
wsm-linux clipboard macos get
echo -n 'hello from linux' | wsm-linux clipboard macos set
wsm-linux screenshot macos -o ~/macos.png   # нужен доступ sshd к Screen Recording
```

`wsm-linux screenshot` требует, чтобы `sshd` (или Терминал) имел разрешение «Запись экрана»: «Системные настройки → Конфиденциальность и безопасность → Запись экрана» — добавьте `sshd-keygen-wrapper`/Терминал и перезапустите Remote Login.

### Приложения и передача файлов

```bash
wsm-linux apps macos --search terminal
wsm-linux apps macos --user-only
wsm-linux open macos --start --wait 120 --view "TextEdit"
wsm-linux desktop export macos --app "TextEdit"
wsm-linux desktop list
wsm-linux transfer push macos ~/Downloads/Example.pkg --open
```

`apps` ищет также в `/System/Applications` и `/System/Applications/Utilities`. `--user-only` ограничивает поиск каталогами `/Applications` и `~/Applications`. В `wsm-linux tui` нажмите `A`, введите часть имени и нажмите `Enter` для запуска или `F2` для создания ярлыка. Ярлык запускает или возобновляет сохранённую ВМ, ждёт Remote Login и открывает приложение внутри гостя. Для графических приложений нужен сеанс пользователя в macOS. При VNC показывается весь рабочий стол, а не отдельное окно.

`transfer push` копирует один обычный файл через SSH. После проверки размера он появляется в `~/Downloads` гостя. Если имя занято, старый файл не заменяется. `--open` открывает `.dmg`, `.pkg` или `.app.zip` в macOS без автоматической установки. Устанавливайте только доверенные пакеты.

## 5. Общая папка через WebDAV

```bash
wsm-linux share ~/Share --port 8080      # на хосте
```

В macOS Finder: **Перейти → Подключиться к серверу** (⌘K) → `http://10.0.2.2:8080/` (QEMU user-mode сеть: `10.0.2.2` — хост). Если включена авторизация (`--user U --password P`), введите её; `--read-only` запрещает запись. Сервер слушает `--bind 127.0.0.1` по умолчанию; `10.0.2.2` из гостя достучится до loopback хоста через slirp.

## 6. Фоновая работа

`wsm-linux start` использует сохранённый план, не создаёт новый. Если `hayated` не запущен, команда сама запускает движок. Настройка необязательного демона описана в [справочнике](REFERENCE.md#повседневная-работа).

```bash
wsm-linux start macos                # для остановленной ВМ
wsm-linux pause macos                # память остаётся выделенной
wsm-linux status macos --qmp         # текущее состояние QEMU
wsm-linux resume macos
wsm-linux shutdown macos             # запрос выключения, как qmp macos powerdown
```

Дождитесь выключения в `wsm-linux status macos`. Если гость не реагирует, `wsm-linux stop macos --timeout 15` завершает процессы и при необходимости применяет SIGKILL. Это не замена штатному выключению: несохранённые данные можно потерять.

## Устранение неполадок

| Симптом | Что проверить |
|---|---|
| `wsm-linux doctor`: `QEMU` fail | установить `qemu-full` (≥ 8.2.2), `qemu-system-x86_64 --version` |
| `ignore_msrs` fail / macOS циклится | `sudo wsm-linux tune --apply`, перезагрузка, затем `cat /sys/module/kvm/parameters/ignore_msrs` → `Y` |
| Нет картинки VNC | `wsm-linux status macos` → поле `vnc`; не отключён ли VNC (`--vnc ""`); `wsm-linux logs macos --kind qemu` |
| `wsm-linux setup recovery` падает на сети | доступ к `osrecovery.apple.com`; повторить; `--out DIR` для другого места; `--no-convert` и конвертация `dmg2img` вручную |
| `wsm-linux ssh` → exit 255 | Remote Login включён? ключ в `authorized_keys`? правильный `ssh.user`/порт? Проверьте `ssh -i ~/.local/share/hayate/assets/ssh/id_ed25519 -p 2222 hayate@127.0.0.1` |
| `wsm-linux screenshot` не PNG | дайте `sshd` разрешение Screen Recording, разблокируйте экран |
| `disk resize` отказ | выключите ВМ через меню гостя или `wsm-linux shutdown macos` и дождитесь остановки |
| Медленно / не хватает памяти | профиль `shizuku`, меньше `memory_mib`, `--no-hugepages`, проверьте `wsm-linux doctor` (memory) |

## Юридическое примечание

macOS — продукт Apple; установка и использование регулируются лицензией Apple (на практике — только на технике Apple). wsm-linux не поставляет файлы Apple и не аффилирован с Apple; ответственность за соблюдение лицензии — на пользователе.
