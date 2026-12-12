//! Routes and handlers for users, todos and comments (see ../SPEC.md).
//!
//! Each handler validates its input, then runs one prepared statement on the reader or writer
//! pool. Writes use `RETURNING`, so a create or update is a single round trip.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{SecondsFormat, Utc};
use rusqlite::{OptionalExtension, Params, Row};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::ApiError;
use crate::extract::{Id, JsonBody, QueryParams, non_empty, parse_id};

/// Every list endpoint returns at most this many rows.
const PAGE: i64 = 100;

pub fn router(db: Db) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/users", get(list_users).post(create_user))
        .route(
            "/users/{id}",
            get(get_user).put(update_user).delete(delete_user),
        )
        .route("/todos", get(list_todos).post(create_todo))
        .route(
            "/todos/{id}",
            get(get_todo).put(update_todo).delete(delete_todo),
        )
        .route("/comments", get(list_comments).post(create_comment))
        .route(
            "/comments/{id}",
            get(get_comment).put(update_comment).delete(delete_comment),
        )
        .fallback(async || ApiError::not_found())
        .method_not_allowed_fallback(async || ApiError::method_not_allowed())
        .with_state(db)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

type Created<T> = (StatusCode, Json<T>);
type ApiResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------------------------
// Rows

#[derive(Serialize)]
struct User {
    id: i64,
    username: String,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct Todo {
    id: i64,
    owner_id: i64,
    title: String,
    body: String,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct Comment {
    id: i64,
    owner_id: i64,
    todo_id: i64,
    body: String,
    created_at: String,
    updated_at: String,
}

/// Maps a row whose columns come in the struct's field order.
trait FromRow: Sized + Send + 'static {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self>;
}

impl FromRow for User {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            username: r.get(1)?,
            created_at: r.get(2)?,
            updated_at: r.get(3)?,
        })
    }
}

impl FromRow for Todo {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            owner_id: r.get(1)?,
            title: r.get(2)?,
            body: r.get(3)?,
            created_at: r.get(4)?,
            updated_at: r.get(5)?,
        })
    }
}

impl FromRow for Comment {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            owner_id: r.get(1)?,
            todo_id: r.get(2)?,
            body: r.get(3)?,
            created_at: r.get(4)?,
            updated_at: r.get(5)?,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Request bodies

#[derive(Deserialize)]
struct UserInput {
    username: String,
}

#[derive(Deserialize)]
struct NewTodo {
    owner_id: i64,
    title: String,
    body: String,
}

#[derive(Deserialize)]
struct TodoInput {
    title: String,
    body: String,
}

#[derive(Deserialize)]
struct NewComment {
    owner_id: i64,
    todo_id: i64,
    body: String,
}

#[derive(Deserialize)]
struct CommentInput {
    body: String,
}

#[derive(Deserialize)]
struct TodoFilter {
    owner_id: Option<String>,
}

#[derive(Deserialize)]
struct CommentFilter {
    todo_id: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Users

/// The 422 message for tables whose writes cannot violate a foreign key.
const NO_REF: &str = "referenced row does not exist";

async fn create_user(
    State(db): State<Db>,
    JsonBody(input): JsonBody<UserInput>,
) -> ApiResult<Created<User>> {
    non_empty(&input.username, "username")?;
    let sql = "INSERT INTO users (username, created_at, updated_at) VALUES (?1, ?2, ?2) \
               RETURNING id, username, created_at, updated_at";
    let user = db
        .write(move |c| insert_returning(c, sql, (input.username, now()), NO_REF))
        .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

async fn list_users(State(db): State<Db>) -> ApiResult<Json<Vec<User>>> {
    let users = db
        .read(|c| {
            select_many(
                c,
                "SELECT id, username, created_at, updated_at FROM users ORDER BY id LIMIT ?1",
                [PAGE],
            )
        })
        .await?;
    Ok(Json(users))
}

async fn get_user(State(db): State<Db>, Id(id): Id) -> ApiResult<Json<User>> {
    let user = db
        .read(move |c| {
            select_one(
                c,
                "SELECT id, username, created_at, updated_at FROM users WHERE id = ?1",
                [id],
            )
        })
        .await?;
    Ok(Json(user))
}

async fn update_user(
    State(db): State<Db>,
    Id(id): Id,
    JsonBody(input): JsonBody<UserInput>,
) -> ApiResult<Json<User>> {
    non_empty(&input.username, "username")?;
    let sql = "UPDATE users SET username = ?1, updated_at = ?2 WHERE id = ?3 RETURNING id, username, created_at, updated_at";
    let user = db
        .write(move |c| update_returning(c, sql, (input.username, now(), id)))
        .await?;
    Ok(Json(user))
}

async fn delete_user(State(db): State<Db>, Id(id): Id) -> ApiResult<StatusCode> {
    db.write(move |c| delete(c, "DELETE FROM users WHERE id = ?1", id))
        .await
}

// ---------------------------------------------------------------------------------------------
// Todos

async fn create_todo(
    State(db): State<Db>,
    JsonBody(input): JsonBody<NewTodo>,
) -> ApiResult<Created<Todo>> {
    non_empty(&input.title, "title")?;
    non_empty(&input.body, "body")?;
    let sql = "INSERT INTO todos (owner_id, title, body, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4) \
               RETURNING id, owner_id, title, body, created_at, updated_at";
    let todo = db
        .write(move |c| {
            insert_returning(
                c,
                sql,
                (input.owner_id, input.title, input.body, now()),
                "owner_id does not exist",
            )
        })
        .await?;
    Ok((StatusCode::CREATED, Json(todo)))
}

async fn list_todos(
    State(db): State<Db>,
    QueryParams(filter): QueryParams<TodoFilter>,
) -> ApiResult<Json<Vec<Todo>>> {
    let owner = filter
        .owner_id
        .as_deref()
        .map(|raw| parse_id(raw, "owner_id"))
        .transpose()?;
    let todos = db
        .read(move |c| match owner {
            Some(owner) => select_many(
                c,
                "SELECT id, owner_id, title, body, created_at, updated_at FROM todos WHERE owner_id = ?1 ORDER BY id LIMIT ?2",
                (owner, PAGE),
            ),
            None => select_many(c, "SELECT id, owner_id, title, body, created_at, updated_at FROM todos ORDER BY id LIMIT ?1", [PAGE]),
        })
        .await?;
    Ok(Json(todos))
}

async fn get_todo(State(db): State<Db>, Id(id): Id) -> ApiResult<Json<Todo>> {
    let todo = db
        .read(move |c| {
            select_one(
                c,
                "SELECT id, owner_id, title, body, created_at, updated_at FROM todos WHERE id = ?1",
                [id],
            )
        })
        .await?;
    Ok(Json(todo))
}

async fn update_todo(
    State(db): State<Db>,
    Id(id): Id,
    JsonBody(input): JsonBody<TodoInput>,
) -> ApiResult<Json<Todo>> {
    non_empty(&input.title, "title")?;
    non_empty(&input.body, "body")?;
    let sql = "UPDATE todos SET title = ?1, body = ?2, updated_at = ?3 WHERE id = ?4 \
               RETURNING id, owner_id, title, body, created_at, updated_at";
    let todo = db
        .write(move |c| update_returning(c, sql, (input.title, input.body, now(), id)))
        .await?;
    Ok(Json(todo))
}

async fn delete_todo(State(db): State<Db>, Id(id): Id) -> ApiResult<StatusCode> {
    db.write(move |c| delete(c, "DELETE FROM todos WHERE id = ?1", id))
        .await
}

// ---------------------------------------------------------------------------------------------
// Comments

async fn create_comment(
    State(db): State<Db>,
    JsonBody(input): JsonBody<NewComment>,
) -> ApiResult<Created<Comment>> {
    non_empty(&input.body, "body")?;
    let sql = "INSERT INTO comments (owner_id, todo_id, body, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4) \
               RETURNING id, owner_id, todo_id, body, created_at, updated_at";
    let params = (input.owner_id, input.todo_id, input.body, now());
    let comment = db
        .write(move |c| insert_returning(c, sql, params, "owner_id or todo_id does not exist"))
        .await?;
    Ok((StatusCode::CREATED, Json(comment)))
}

async fn list_comments(
    State(db): State<Db>,
    QueryParams(filter): QueryParams<CommentFilter>,
) -> ApiResult<Json<Vec<Comment>>> {
    let todo = filter
        .todo_id
        .as_deref()
        .map(|raw| parse_id(raw, "todo_id"))
        .transpose()?;
    let comments = db
        .read(move |c| match todo {
            Some(todo) => select_many(
                c,
                "SELECT id, owner_id, todo_id, body, created_at, updated_at FROM comments WHERE todo_id = ?1 ORDER BY id LIMIT ?2",
                (todo, PAGE),
            ),
            None => select_many(c, "SELECT id, owner_id, todo_id, body, created_at, updated_at FROM comments ORDER BY id LIMIT ?1", [PAGE]),
        })
        .await?;
    Ok(Json(comments))
}

async fn get_comment(State(db): State<Db>, Id(id): Id) -> ApiResult<Json<Comment>> {
    let comment = db
        .read(move |c| select_one(c, "SELECT id, owner_id, todo_id, body, created_at, updated_at FROM comments WHERE id = ?1", [id]))
        .await?;
    Ok(Json(comment))
}

async fn update_comment(
    State(db): State<Db>,
    Id(id): Id,
    JsonBody(input): JsonBody<CommentInput>,
) -> ApiResult<Json<Comment>> {
    non_empty(&input.body, "body")?;
    let sql = "UPDATE comments SET body = ?1, updated_at = ?2 WHERE id = ?3 \
               RETURNING id, owner_id, todo_id, body, created_at, updated_at";
    let comment = db
        .write(move |c| update_returning(c, sql, (input.body, now(), id)))
        .await?;
    Ok(Json(comment))
}

async fn delete_comment(State(db): State<Db>, Id(id): Id) -> ApiResult<StatusCode> {
    db.write(move |c| delete(c, "DELETE FROM comments WHERE id = ?1", id))
        .await
}

// ---------------------------------------------------------------------------------------------
// Statement helpers (all run inside the blocking task, on a cached prepared statement)

/// UTC, RFC 3339, milliseconds: `2026-12-12T10:04:05.123Z`.
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn select_one<T: FromRow>(
    c: &rusqlite::Connection,
    sql: &str,
    params: impl Params,
) -> ApiResult<T> {
    let row = c
        .prepare_cached(sql)?
        .query_row(params, T::from_row)
        .optional()?;
    row.ok_or_else(ApiError::not_found)
}

fn select_many<T: FromRow>(
    c: &rusqlite::Connection,
    sql: &str,
    params: impl Params,
) -> ApiResult<Vec<T>> {
    let mut stmt = c.prepare_cached(sql)?;
    let rows = stmt
        .query_map(params, T::from_row)?
        .collect::<rusqlite::Result<Vec<T>>>()?;
    Ok(rows)
}

/// `missing_ref` is the 422 message when a foreign key points nowhere.
fn insert_returning<T: FromRow>(
    c: &rusqlite::Connection,
    sql: &str,
    params: impl Params,
    missing_ref: &'static str,
) -> ApiResult<T> {
    c.prepare_cached(sql)?
        .query_row(params, T::from_row)
        .map_err(|e| ApiError::from_write(e, missing_ref))
}

fn update_returning<T: FromRow>(
    c: &rusqlite::Connection,
    sql: &str,
    params: impl Params,
) -> ApiResult<T> {
    let row = c
        .prepare_cached(sql)?
        .query_row(params, T::from_row)
        .optional()
        .map_err(|e| ApiError::from_write(e, NO_REF))?;
    row.ok_or_else(ApiError::not_found)
}

fn delete(c: &rusqlite::Connection, sql: &str, id: i64) -> ApiResult<StatusCode> {
    match c.prepare_cached(sql)?.execute([id])? {
        0 => Err(ApiError::not_found()),
        _ => Ok(StatusCode::NO_CONTENT),
    }
}
