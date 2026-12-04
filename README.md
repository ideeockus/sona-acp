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

Предохранители (D100) по умолчанию: 30 Run и $5 на цепочку, 20 пробуждений агента за 10 минут. Настраиваются в `[limits]`. Стоимость берётся из отчёта Pi; если Pi не знает цену модели, Run стоит $0 и денежный лимит не сработает.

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

1. Сеть для агентов, один раз (D88):

   ```text
   docker network create --subnet 172.30.0.0/24 \
     -o com.docker.network.bridge.enable_icc=false sona-agents
   ```

2. Конфиг — как в [control-plane.example.toml](control-plane.example.toml): API слушает шлюз этой сети, `172.30.0.1:7700`, и наружу не смотрит.
3. `control-plane init`, затем `control-plane serve` под systemd или другим супервизором, ключи провайдера — в его окружении.
4. UI: `npm --prefix ui ci && npm --prefix ui run build`, содержимое `ui/dist` — в каталог, который раздаёт прокси.
5. TLS, статика и `/v1` — reverse proxy на поддомене `dash.`, пример — [deploy/Caddyfile](deploy/Caddyfile). Cookie сессии ходит только по HTTPS, поэтому без прокси UI с другой машины не работает.

Firewall хоста пока на операторе (G5): агенту нужен только API, но сейчас у него открыт исходящий интернет (G3).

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
