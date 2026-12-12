# todo-server: the app every implementation builds

One HTTP JSON API over one SQLite database, built three times (Go, Rust, Writ) so the three can be
compared. Every implementation must behave exactly as described here; `conformance.py` checks it.

```mermaid
erDiagram
    users ||--o{ todos : owns
    users ||--o{ comments : writes
    todos ||--o{ comments : has
    users { int id string username string created_at string updated_at }
    todos { int id int owner_id string title string body string created_at string updated_at }
    comments { int id int owner_id int todo_id string body string created_at string updated_at }
```

## Runtime

* Listen on `0.0.0.0:$PORT` (default `8080`).
* Open the SQLite file at `$DB_PATH` (default `/data/todo.db`), creating it if needed.
* At startup, run `schema.sql` (this directory) as is. Each implementation embeds or copies the same file.
  Do not edit it.
* Timestamps are UTC, RFC 3339 with milliseconds: `2026-12-12T10:04:05.123Z`. `created_at` is set on
  create; `updated_at` is set on create and on every update.
* Plain HTTP/1.1. Keep-alive is allowed but not required.

## Resources

All bodies are JSON (`Content-Type: application/json`). Field names and types are exact.

| Resource | JSON |
|---|---|
| user | `{"id": 1, "username": "ada", "created_at": "...", "updated_at": "..."}` |
| todo | `{"id": 1, "owner_id": 1, "title": "t", "body": "b", "created_at": "...", "updated_at": "..."}` |
| comment | `{"id": 1, "owner_id": 1, "todo_id": 1, "body": "b", "created_at": "...", "updated_at": "..."}` |

## Endpoints

| Method and path | Request body | Success |
|---|---|---|
| `GET /health` | – | `200 {"status": "ok"}` |
| `POST /users` | `{"username"}` | `201` user |
| `GET /users` | – | `200` list of users, ascending `id`, at most 100 |
| `GET /users/{id}` | – | `200` user |
| `PUT /users/{id}` | `{"username"}` | `200` user |
| `DELETE /users/{id}` | – | `204`, no body; the user's todos and comments go too (cascade) |
| `POST /todos` | `{"owner_id", "title", "body"}` | `201` todo |
| `GET /todos` | – | `200` list, ascending `id`, at most 100; `?owner_id=N` filters |
| `GET /todos/{id}` | – | `200` todo |
| `PUT /todos/{id}` | `{"title", "body"}` | `200` todo |
| `DELETE /todos/{id}` | – | `204`; its comments go too |
| `POST /comments` | `{"owner_id", "todo_id", "body"}` | `201` comment |
| `GET /comments` | – | `200` list, ascending `id`, at most 100; `?todo_id=N` filters |
| `GET /comments/{id}` | – | `200` comment |
| `PUT /comments/{id}` | `{"body"}` | `200` comment |
| `DELETE /comments/{id}` | – | `204` |

## Errors

Every error is `{"error": "<a short message>"}` with:

| Status | When |
|---|---|
| `400` | The body is not JSON, a required field is missing or has the wrong type, a string field is empty, or an id in the path is not a positive integer. |
| `404` | No row with that id, or an unknown path. |
| `405` | A known path with another method. |
| `409` | `username` already taken (on create or update). |
| `422` | `owner_id` or `todo_id` refers to a row that does not exist. |

Unknown extra fields in a request body are ignored.
