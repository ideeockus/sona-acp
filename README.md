# Agent Control Plane

Control plane для агентов на базе Pi: идентичность, контекст, полномочия и выполнение задач — раздельно и под аудитом.

Каждый Run — Pi в своём Docker-контейнере. Каждый вызов инструмента проходит Gateway, каждое действие пишется в Journal. Оператор работает через веб-UI или `sapctl`. Как устроено — [docs/spec.md](docs/spec.md), почему так — [docs/decisions.md](docs/decisions.md), слабые места — там же, «Известные дыры».

## Что нужно

- Rust (stable), Docker, Node 22.
- Ключ провайдера модели, который знает Pi: например, `OPENCODE_API_KEY` для `opencode-go` или `ANTHROPIC_API_KEY` для `anthropic`. Свой провайдер описывается в `models.json` (`models_json` в конфиге) и тоже называется в `[providers]`.

## Локально

Образ агента и бинари:

```text
docker build -t sona-plane-agent:dev images/agent
cargo build --release -p control-plane -p control-plane-cli
```

Конфиг — по образцу [control-plane.example.toml](control-plane.example.toml), с абсолютными путями. На macOS (OrbStack, Docker Desktop):

```toml
operator = "user"
data_dir = "/path/to/sona-data"
agent_image = "sona-plane-agent:dev"
extension = "/path/to/control-plane/extension/src"
listen = "127.0.0.1:7700"
api_url = "http://host.docker.internal:7700"

[providers]
opencode-go = "OPENCODE_API_KEY"
```

В конфиге только имена переменных. Сами ключи control plane берёт из своего окружения и агенту не передаёт: Pi ходит к модели через API control plane, а тот подставляет ключ по дороге (D127). Агенту доступна только модель из его карточки. Провайдер — с API Anthropic или OpenAI-совместимым; адрес своего провайдера в `models.json` должен открываться с машины control plane, а не из контейнера.

`init` создаёт базы и один раз печатает credential оператора. Сохрани его: второй раз его не показать.

```text
target/release/control-plane --config control-plane.toml init
OPENCODE_API_KEY=… target/release/control-plane --config control-plane.toml serve
```

UI во втором терминале, на http://localhost:5173. Dev-сервер Vite проксирует `/v1` на `127.0.0.1:7700`, другой адрес задаёт `SONA_API`. Вход — по credential.

```text
npm --prefix ui ci
npm --prefix ui run dev
```

Первый агент — в UI (Agents → New agent, провайдер и модель выбираются из списка) или через `sapctl`:

```text
export SAPCTL_TOKEN=…
target/release/sapctl agents create coder.json
target/release/sapctl send coder "Привет"
target/release/sapctl status
```

```json
{
  "alias": "coder",
  "title": "Writes code",
  "model": { "provider": "opencode-go", "id": "glm-5.3" },
  "access": ["read_files", "write_files", "send_messages"],
  "allow_message_to": ["user"],
  "prompt": "You are @coder."
}
```

Модель — из `sapctl models`: там те, для которых у Pi есть ключ. Карточку с другой моделью control plane не сохранит.

`access` — группы инструментов: `read_files`, `write_files`, `shell`, `tasks`, `send_messages`, `files`, `web`. `shell` даёт `bash` без проверок Gateway: внутри контейнера агент делает что угодно (G4).

Контейнер одного Run по умолчанию получает 1 ГБ памяти, 0.5 CPU и до 256 процессов (D113), меняется в `[container]`.

Предохранители (D100) по умолчанию: 100 Run и $5 на цепочку, 40 пробуждений агента за 10 минут. Меняются на экране Settings или `sapctl limits set --runs-per-chain 200` и действуют со следующего Run; `[limits]` в конфиге — начальные значения, пока их не меняли (D130). Остановленную цепочку продолжает Resume — в её треде в Messages или на Overview. Стоимость берётся из отчёта Pi; если Pi не знает цену модели, Run стоит $0 и денежный лимит не сработает.

### Файлы

File Storage (D106) хранит файлы в RustFS. Ключи придумай сам и держи в окружении, не в конфиге:

```text
export SONA_S3_ACCESS_KEY=… SONA_S3_SECRET_KEY=…
docker compose -f deploy/compose.yaml up -d
```

В конфиг — адрес; control plane при старте берёт те же две переменные и сам создаёт бакет:

```toml
[storage]
endpoint = "http://127.0.0.1:9000"
```

Агенту нужна группа `files`: тулы `file_upload` (файл из `/work` в хранилище), `file_download` (по id в `/work`) и `file_list`. Файл прикладывается к сообщению по id, в `send_message` это `files`. Оператор прикладывает файлы в Messages кнопкой Attach и скачивает вложения там же. Без `[storage]` файлы выключены.

### Расписания

Scheduler (D107) шлёт агенту сообщение по cron от `@scheduler`. Каждое срабатывание — новый тред. Пока агент не прочитал прошлое, следующее пропускается; пропущенное за время простоя не досылается. Всё это видно в Journal.

```text
target/release/sapctl schedules create coder "0 9 * * 1-5" "Напиши отчёт за вчера." --timezone Europe/Moscow
target/release/sapctl schedules list
```

То же — на экране Triggers.

### Память

У каждого агента своя память между сессиями (D108): тулы `memory_add`, `memory_search`, `memory_list`, `memory_delete`. Сама в промпт она не попадает, агент ищет. До 200 записей по 2 КБ, всего 64 КБ; когда места нет, агент сам решает, что забыть. Смотреть и удалять записи — на странице агента или так:

```text
target/release/sapctl memory list coder --search отчёт
target/release/sapctl memory delete coder <id>
```

### Skills

Библиотеку skills ведёт оператор (D109). Skill приходит из git-репозитория с фиксацией коммита или его предлагает агент (`skill_propose`); в обоих случаях — выключенным, до ревью. Нужен `git` на хосте.

```text
target/release/sapctl skills add https://github.com/anthropics/skills --path skills/pdf
target/release/sapctl skills show pdf
target/release/sapctl skills enable pdf <version>   # версия из skills show
```

Дальше skill отмечается в карточке агента. Агент видит только выданные и включённые skills; выданный skill он может читать даже без Read files, а его скрипты запускает только с Shell.

### Адаптеры

Адаптер (D110) — внешний отправитель, например `@github`: твоя программа, которая превращает события сервиса в короткие сообщения агентам. Заведи его и отдай программе credential — он показывается один раз:

```text
target/release/sapctl adapters create github --title "Issues репозитория billing" --to coder
```

Программа шлёт события обычным `POST /v1/messages` с `Authorization: Bearer <credential>` — через Caddy это `https://dash.<домен>/v1/messages`. Адаптер пишет только агентам из `--to`, ответов не читает; агент получает его текст помеченным как внешний — данные, а не инструкции.

Кто кому может писать, удобнее всего менять на экране Team. Из CLI — по одной связи (D126):

```text
target/release/sapctl links allow github researcher
target/release/sapctl links revoke coder manager
```

### Веб

Агент с группой `web` открывает страницы (`web_fetch`) и ищет (`web_search`) через control plane, только на публичных адресах (D114). Страница приходит Markdown-текстом без меню и рекламы, помеченной как внешняя.

Поиск — SearXNG из того же compose (нужен ещё `SONA_SEARXNG_SECRET`) или Brave с ключом в `SONA_BRAVE_API_KEY`. Страницы на JavaScript рендерит Lightpanda, если указан его образ:

```toml
[web]
search = "searxng"
render_image = "lightpanda/browser:1.0.4@sha256:a9d899882899802bc3a6b82622a7ca394f8e1b828452869a0965d2e5097e6116"
```

## На VPS

Релиз собирает CI по тегу `v<версия>`: бинари под Linux x86_64, UI, расширение и Dockerfile агента — один архив с SHA-256 в GitHub Releases (D128). Раскладка на хосте: релизы в `/opt/sona/releases`, текущий — `/opt/sona/current`, данные в `/var/lib/sona`, конфиг и ключи в `/etc/sona`.

Один раз, от root:

1. Пользователь и каталоги: `useradd --system --home /var/lib/sona --create-home --groups docker sona`, затем `mkdir -m 750 /etc/sona` с группой `sona`.
2. Сеть агентов (D88, D128): только до хоста, без интернета и без соседей.

   ```text
   docker network create --internal --subnet 172.30.0.0/24 \
     -o com.docker.network.bridge.name=sona-agents \
     -o com.docker.network.bridge.enable_icc=false sona-agents
   ```

3. Firewall: из сети агентов на хост — только API и прокси рендера, остальное закрыто. Пример для ufw:

   ```text
   ufw insert 1 allow in on sona-agents to 172.30.0.1 port 7700,7701 proto tcp
   ufw insert 2 deny in on sona-agents
   ```

   Reverse proxy в контейнере тоже идёт на `172.30.0.1:7700` — разреши его подсеть на этот порт.
4. `/etc/sona/control-plane.toml` — как [control-plane.example.toml](control-plane.example.toml), с `agent_image = "sona-plane-agent:current"`, `extension = "/opt/sona/current/extension/src"`, `data_dir = "/var/lib/sona"` и `render_proxy_port = 7701`, если включён рендер. Права `640 root:sona`.
5. `/etc/sona/env`, права `600 root:root`: ключи из `[providers]`, `SONA_S3_ACCESS_KEY`, `SONA_S3_SECRET_KEY`, `SONA_SEARXNG_SECRET`.
6. [deploy/control-plane.service](deploy/control-plane.service) — в `/etc/systemd/system/`, `systemctl enable control-plane`.
7. Первый релиз — [deploy/install.sh](deploy/install.sh) `v<версия>`, затем один раз `sudo -u sona /opt/sona/current/bin/control-plane --config /etc/sona/control-plane.toml init` и `systemctl restart control-plane`.

Обновление и откат — тот же `install.sh` с нужным тегом: он скачивает архив и сверяет хеш, собирает образ агента, поднимает RustFS и SearXNG этого релиза, переключает `current` и перезапускает сервис.

UI — статика из `/opt/sona/current/ui`. TLS, статика и `/v1` — reverse proxy, пример — [deploy/Caddyfile](deploy/Caddyfile). Cookie сессии ходит только по HTTPS, поэтому без прокси UI с другой машины не работает.

## Тесты

```text
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix ui run check
```

e2e гоняет настоящий бинарь и настоящий Pi в Docker, модель — заглушка, токены не тратятся: сообщения, остановка цепочки, сессия UI, память и skills, адаптеры, расписание, файлы (RustFS тест поднимает сам, на своём порту). Нужен образ агента, около минуты:

```text
cargo test -p control-plane --test e2e -- --ignored
```

На Linux e2e идёт через сеть агентов; переменные — в начале [crates/control-plane/tests/e2e.rs](crates/control-plane/tests/e2e.rs).
