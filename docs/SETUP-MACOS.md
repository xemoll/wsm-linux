# Установка macOS и работа с гостем

Ниже — полный путь от чистой Arch/Omarchy до macOS-гостя. Команды с `$` — на хосте, `#` — внутри гостя (Терминал macOS).

## 0. Что нужно на хосте

- KVM с аппаратной виртуализацией (SVM на AMD / VT-x на Intel), пользователь в группе `kvm`;
- **QEMU ≥ 8.2.2** (`qemu-system-x86_64`), `qemu-img`, `dmg2img`, `openssh`, `curl`;
- 8 GiB свободной RAM (профиль `shizuku` — 4 GiB), ~64 GiB диска;
- на AMD — `ignore_msrs=1` (см. шаг 2). Без него macOS на AMD обычно паниковала/перезагружалась на старте.

```bash
bash scripts/install-deps-arch.sh
# или: sudo pacman -S --needed base-devel cmake ninja rust qemu-full openssh curl python
make && sudo make install
wsm-linux doctor
```

`wsm-linux doctor` показывает 15 проверок; `fail` означает, что запускать macOS рано, `warn` — что можно работать, но что-то не идеально. Для каждой проблемы печатается `fix:`.

## 1. Настройка ядра (`ignore_msrs`, hugepages)

```bash
sudo wsm-linux tune --apply                 # /etc/modprobe.d/hayate-kvm.conf + /sys/.../ignore_msrs=1
sudo wsm-linux tune --apply --hugepages 8192   # опционально: пул 2 MiB страниц на 8 GiB
```

- `wsm-linux tune --apply` пишет `options kvm ignore_msrs=1 report_ignored_msrs=0` в `/etc/modprobe.d/hayate-kvm.conf` и пытается применить параметр на лету. Если в выводе есть «ignore_msrs is not active yet» — **перезагрузитесь**.
- `--hugepages N` выделяет `N` MiB в 2 MiB страницах (`/proc/sys/vm/nr_hugepages`) и создаёт `/etc/sysctl.d/90-hayate-hugepages.conf`. Если пул выделился не полностью, `tune` об этом скажет (фрагментация памяти — поможет перезагрузка).
- Проверка: `wsm-linux doctor` → `KVM ignore_msrs [ OK ]`; `wsm-linux plan macos` покажет `memory backend file (2M hugepages)`.

## 2. Ассеты: OpenCore, OVMF, восстановительный образ

```bash
wsm-linux setup opencore          # OpenCore.qcow2 + OVMF (если edk2-ovmf не установлен)
wsm-linux setup recovery --product sonoma   # macOS 14 Sonoma; список продуктов при ошибке
```

- `setup opencore` скачивает с закреплённого коммита OSX-KVM `OpenCore.qcow2`, `OVMF_CODE_4M.fd`, `OVMF_VARS-1920x1080.fd` в `~/.local/share/hayate/assets/` и проверяет SHA-256 загруженных файлов. Альтернативы: `--from-file FILE` (готовый qcow2), `--from-efi DIR` (собрать OpenCore.qcow2 из EFI-каталога), `--from-url URL`, `--skip-ovmf`.
- `setup recovery --product sonoma` обращается к сервису восстановления Apple, скачивает chunklist и DMG, проверяет RSA-подпись chunklist и целостность DMG, затем конвертирует DMG в `BaseSystem.img` через `dmg2img`. Образ переиспользуется при совпадении версии и метаданных файла. Для старого кэша без метки продукта понадобится повторная загрузка (`--force` — перекачать, `--no-convert` — оставить только DMG). Доступные продукты: см. строку ошибки при неверном `--product` (sonoma, ventura, monterey, big-sur и др.).
- Проверка: `wsm-linux doctor` → OVMF/OpenCore/recovery — `OK` (recovery может быть `INFO`, пока не скачан).

## 3. Диск и установка

```bash
wsm-linux disk create macos --size 64G
wsm-linux up macos --install
```

- `--install` добавляет в план `BaseSystem.img` (`-drive ...`), чтобы загрузиться в установщик macOS. `--size` принимает `G/M/T` (64G), `GiB` и т. п.
- В логе (`wsm-linux logs macos --kind qemu`, а также `plan.qmp`/`VNC`) будет VNC-адрес: по умолчанию `127.0.0.1:<случайный порт>` (в плане — `127.0.0.1:0`, QEMU выбирает свободный порт). Посмотреть адрес: `wsm-linux status macos` (поле `vnc`) или подключиться любым VNC-клиентом к `127.0.0.1:<порт>`.
- В окне VNC (OpenCore boot picker) выберите установщик macOS. Разметка диска в «Дисковой утилите»: `disk.qcow2` отображается как SATA-диск; создайте APFS-том/раздел и установите macOS.
- После установки остановите VM (`Ctrl-C` в foreground или `wsm-linux stop macos`) и запускайте без `--install`:

```bash
wsm-linux up macos
```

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

4. Аккаунт в `config.toml`: `[ssh] user = "hayate"` — замените на имя пользователя macOS (или передайте в командах). Порт хоста — `ssh_port = 2222` (проброс `127.0.0.1:2222 → guest:22`), внутренний порт в `[ssh] port = 22`.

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

## 5. Общая папка через WebDAV

```bash
wsm-linux share ~/Share --port 8080      # на хосте
```

В macOS Finder: **Перейти → Подключиться к серверу** (⌘K) → `http://10.0.2.2:8080/` (QEMU user-mode сеть: `10.0.2.2` — хост). Если включена авторизация (`--user U --password P`), введите её; `--read-only` запрещает запись. Сервер слушает `--bind 127.0.0.1` по умолчанию; `10.0.2.2` из гостя достучится до loopback хоста через slirp.

## 6. Фоновая работа

```bash
wsm-linux up macos --detach        # один раз создаст plan.json и оставит движок/QEMU в фоне
mkdir -p ~/.config/systemd/user
cp /usr/local/share/systemd/user/hayated.service ~/.config/systemd/user/
systemctl --user daemon-reload && systemctl --user enable --now hayated
wsm-linux start macos              # старт через демон (plan.json уже есть)
wsm-linux status macos             # PID, RSS, потоки, CPU-время
wsm-linux status macos --qmp       # живой QMP-статус
wsm-linux stop macos --timeout 15
wsm-linux logs macos --kind serial -f
```

`hayate-tui` — интерактивный дашборд: список VM, `j/k` — выбор, `s` — старт, `x` — остановка, `r` — обновить, `q` — выход.

## Устранение неполадок

| Симптом | Что проверить |
|---|---|
| `wsm-linux doctor`: `QEMU` fail | установить `qemu-full` (≥ 8.2.2), `qemu-system-x86_64 --version` |
| `ignore_msrs` fail / macOS циклится | `sudo wsm-linux tune --apply`, перезагрузка, затем `cat /sys/module/kvm/parameters/ignore_msrs` → `Y` |
| Нет картинки VNC | `wsm-linux status macos` → поле `vnc`; не отключён ли VNC (`--vnc ""`); `wsm-linux logs macos --kind qemu` |
| `wsm-linux setup recovery` падает на сети | доступ к `osrecovery.apple.com`; повторить; `--out DIR` для другого места; `--no-convert` и конвертация `dmg2img` вручную |
| `wsm-linux ssh` → exit 255 | Remote Login включён? ключ в `authorized_keys`? правильный `ssh.user`/порт? Проверьте `ssh -i ~/.local/share/hayate/assets/ssh/id_ed25519 -p 2222 hayate@127.0.0.1` |
| `wsm-linux screenshot` не PNG | дайте `sshd` разрешение Screen Recording, разблокируйте экран |
| `disk resize` отказ | остановите VM (`wsm-linux stop`) — растущий диск нельзя менять на ходу |
| Медленно / не хватает памяти | профиль `shizuku`, меньше `memory_mib`, `--no-hugepages`, проверьте `wsm-linux doctor` (memory) |

## Юридическое примечание

macOS — продукт Apple; установка и использование регулируются лицензией Apple (на практике — только на технике Apple). wsm-linux не поставляет файлы Apple и не аффилирован с Apple; ответственность за соблюдение лицензии — на пользователе.
