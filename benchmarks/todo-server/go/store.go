package main

import (
	"database/sql"
	_ "embed"
	"errors"
	"fmt"
	"net/url"
	"runtime"
	"time"

	"github.com/mattn/go-sqlite3"
)

// schema.sql is a byte-for-byte copy of ../schema.sql; schema_test.go guards against drift.
//
//go:generate cp ../schema.sql schema.sql
//go:embed schema.sql
var schema string

var (
	errNotFound   = errors.New("not found")
	errConflict   = errors.New("username already taken")
	errMissingRef = errors.New("referenced row does not exist")
)

const listLimit = 100

type user struct {
	ID        int64  `json:"id"`
	Username  string `json:"username"`
	CreatedAt string `json:"created_at"`
	UpdatedAt string `json:"updated_at"`
}

type todo struct {
	ID        int64  `json:"id"`
	OwnerID   int64  `json:"owner_id"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
	UpdatedAt string `json:"updated_at"`
}

type comment struct {
	ID        int64  `json:"id"`
	OwnerID   int64  `json:"owner_id"`
	TodoID    int64  `json:"todo_id"`
	Body      string `json:"body"`
	CreatedAt string `json:"created_at"`
	UpdatedAt string `json:"updated_at"`
}

// store keeps one writer connection and a pool of readers. SQLite allows a single writer
// at a time, so queueing writes in database/sql beats several connections spinning on
// busy_timeout; WAL lets the readers run alongside it.
type store struct {
	w, r *sql.DB

	insertUser, updateUser, deleteUser           *sql.Stmt
	getUser, listUsers                           *sql.Stmt
	insertTodo, updateTodo, deleteTodo           *sql.Stmt
	getTodo, listTodos, listTodosByOwner         *sql.Stmt
	insertComment, updateComment, deleteComment  *sql.Stmt
	getComment, listComments, listCommentsByTodo *sql.Stmt
}

func openStore(path string) (*store, error) {
	w, err := openPool(path, 1, false)
	if err != nil {
		return nil, err
	}
	if _, err := w.Exec(schema); err != nil {
		w.Close()
		return nil, fmt.Errorf("apply schema: %w", err)
	}
	r, err := openPool(path, max(4, 2*runtime.GOMAXPROCS(0)), true)
	if err != nil {
		w.Close()
		return nil, err
	}
	s := &store{w: w, r: r}
	if err := s.prepare(); err != nil {
		s.Close()
		return nil, err
	}
	return s, nil
}

// openPool sets the per-connection pragmas in the DSN: schema.sql's PRAGMAs only reach
// the one connection that runs it, and foreign_keys must be on for every writer.
func openPool(path string, size int, readOnly bool) (*sql.DB, error) {
	q := url.Values{}
	q.Set("_journal_mode", "WAL")
	q.Set("_synchronous", "NORMAL")
	q.Set("_foreign_keys", "on")
	q.Set("_busy_timeout", "5000")
	// database/sql never shares a connection between goroutines, so SQLite's mutex is redundant.
	q.Set("_mutex", "no")
	if readOnly {
		q.Set("_query_only", "on")
	}
	db, err := sql.Open("sqlite3", "file:"+path+"?"+q.Encode())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(size)
	db.SetMaxIdleConns(size)
	db.SetConnMaxLifetime(0)
	db.SetConnMaxIdleTime(0)
	if err := db.Ping(); err != nil {
		db.Close()
		return nil, fmt.Errorf("open %s: %w", path, err)
	}
	return db, nil
}

func (s *store) prepare() error {
	const (
		userCols    = "id, username, created_at, updated_at"
		todoCols    = "id, owner_id, title, body, created_at, updated_at"
		commentCols = "id, owner_id, todo_id, body, created_at, updated_at"
	)
	lim := fmt.Sprintf(" ORDER BY id LIMIT %d", listLimit)
	stmts := []struct {
		db   *sql.DB
		dst  **sql.Stmt
		text string
	}{
		{s.w, &s.insertUser, "INSERT INTO users (username, created_at, updated_at) VALUES (?, ?, ?)"},
		{s.w, &s.updateUser, "UPDATE users SET username = ?, updated_at = ? WHERE id = ? RETURNING " + userCols},
		{s.w, &s.deleteUser, "DELETE FROM users WHERE id = ?"},
		{s.r, &s.getUser, "SELECT " + userCols + " FROM users WHERE id = ?"},
		{s.r, &s.listUsers, "SELECT " + userCols + " FROM users" + lim},

		{s.w, &s.insertTodo, "INSERT INTO todos (owner_id, title, body, created_at, updated_at) VALUES (?, ?, ?, ?, ?)"},
		{s.w, &s.updateTodo, "UPDATE todos SET title = ?, body = ?, updated_at = ? WHERE id = ? RETURNING " + todoCols},
		{s.w, &s.deleteTodo, "DELETE FROM todos WHERE id = ?"},
		{s.r, &s.getTodo, "SELECT " + todoCols + " FROM todos WHERE id = ?"},
		{s.r, &s.listTodos, "SELECT " + todoCols + " FROM todos" + lim},
		{s.r, &s.listTodosByOwner, "SELECT " + todoCols + " FROM todos WHERE owner_id = ?" + lim},

		{s.w, &s.insertComment, "INSERT INTO comments (owner_id, todo_id, body, created_at, updated_at) VALUES (?, ?, ?, ?, ?)"},
		{s.w, &s.updateComment, "UPDATE comments SET body = ?, updated_at = ? WHERE id = ? RETURNING " + commentCols},
		{s.w, &s.deleteComment, "DELETE FROM comments WHERE id = ?"},
		{s.r, &s.getComment, "SELECT " + commentCols + " FROM comments WHERE id = ?"},
		{s.r, &s.listComments, "SELECT " + commentCols + " FROM comments" + lim},
		{s.r, &s.listCommentsByTodo, "SELECT " + commentCols + " FROM comments WHERE todo_id = ?" + lim},
	}
	for _, st := range stmts {
		p, err := st.db.Prepare(st.text)
		if err != nil {
			return fmt.Errorf("prepare %q: %w", st.text, err)
		}
		*st.dst = p
	}
	return nil
}

// Close closes both pools; their prepared statements go with them.
func (s *store) Close() {
	s.r.Close()
	s.w.Close()
}

func now() string {
	return time.Now().UTC().Format("2006-01-02T15:04:05.000Z")
}

// mapErr turns driver errors into the store's sentinel errors.
func mapErr(err error) error {
	var se sqlite3.Error
	switch {
	case errors.Is(err, sql.ErrNoRows):
		return errNotFound
	case errors.As(err, &se) && se.ExtendedCode == sqlite3.ErrConstraintUnique:
		return errConflict
	case errors.As(err, &se) && se.ExtendedCode == sqlite3.ErrConstraintForeignKey:
		return errMissingRef
	}
	return err
}

func scanUser(row interface{ Scan(...any) error }) (user, error) {
	var u user
	err := row.Scan(&u.ID, &u.Username, &u.CreatedAt, &u.UpdatedAt)
	return u, mapErr(err)
}

func scanTodo(row interface{ Scan(...any) error }) (todo, error) {
	var t todo
	err := row.Scan(&t.ID, &t.OwnerID, &t.Title, &t.Body, &t.CreatedAt, &t.UpdatedAt)
	return t, mapErr(err)
}

func scanComment(row interface{ Scan(...any) error }) (comment, error) {
	var c comment
	err := row.Scan(&c.ID, &c.OwnerID, &c.TodoID, &c.Body, &c.CreatedAt, &c.UpdatedAt)
	return c, mapErr(err)
}

// list runs a query and scans every row; it returns an empty, non-nil slice when nothing
// matches so the JSON is [] rather than null.
func list[T any](stmt *sql.Stmt, scan func(interface{ Scan(...any) error }) (T, error), args ...any) ([]T, error) {
	rows, err := stmt.Query(args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := make([]T, 0, 16)
	for rows.Next() {
		v, err := scan(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, v)
	}
	return out, rows.Err()
}

// insert runs an INSERT and returns the new row id.
func insert(stmt *sql.Stmt, args ...any) (int64, error) {
	res, err := stmt.Exec(args...)
	if err != nil {
		return 0, mapErr(err)
	}
	return res.LastInsertId()
}

// remove runs a DELETE by id and reports errNotFound when no row matched.
func remove(stmt *sql.Stmt, id int64) error {
	res, err := stmt.Exec(id)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return err
	}
	if n == 0 {
		return errNotFound
	}
	return nil
}

func (s *store) CreateUser(username string) (user, error) {
	ts := now()
	id, err := insert(s.insertUser, username, ts, ts)
	return user{ID: id, Username: username, CreatedAt: ts, UpdatedAt: ts}, err
}

func (s *store) GetUser(id int64) (user, error) { return scanUser(s.getUser.QueryRow(id)) }
func (s *store) ListUsers() ([]user, error)     { return list(s.listUsers, scanUser) }
func (s *store) DeleteUser(id int64) error      { return remove(s.deleteUser, id) }

func (s *store) UpdateUser(id int64, username string) (user, error) {
	return scanUser(s.updateUser.QueryRow(username, now(), id))
}

func (s *store) CreateTodo(ownerID int64, title, body string) (todo, error) {
	ts := now()
	id, err := insert(s.insertTodo, ownerID, title, body, ts, ts)
	return todo{ID: id, OwnerID: ownerID, Title: title, Body: body, CreatedAt: ts, UpdatedAt: ts}, err
}

func (s *store) GetTodo(id int64) (todo, error) { return scanTodo(s.getTodo.QueryRow(id)) }
func (s *store) DeleteTodo(id int64) error      { return remove(s.deleteTodo, id) }

func (s *store) ListTodos(ownerID int64) ([]todo, error) {
	if ownerID > 0 {
		return list(s.listTodosByOwner, scanTodo, ownerID)
	}
	return list(s.listTodos, scanTodo)
}

func (s *store) UpdateTodo(id int64, title, body string) (todo, error) {
	return scanTodo(s.updateTodo.QueryRow(title, body, now(), id))
}

func (s *store) CreateComment(ownerID, todoID int64, body string) (comment, error) {
	ts := now()
	id, err := insert(s.insertComment, ownerID, todoID, body, ts, ts)
	return comment{ID: id, OwnerID: ownerID, TodoID: todoID, Body: body, CreatedAt: ts, UpdatedAt: ts}, err
}

func (s *store) GetComment(id int64) (comment, error) { return scanComment(s.getComment.QueryRow(id)) }
func (s *store) DeleteComment(id int64) error         { return remove(s.deleteComment, id) }

func (s *store) ListComments(todoID int64) ([]comment, error) {
	if todoID > 0 {
		return list(s.listCommentsByTodo, scanComment, todoID)
	}
	return list(s.listComments, scanComment)
}

func (s *store) UpdateComment(id int64, body string) (comment, error) {
	return scanComment(s.updateComment.QueryRow(body, now(), id))
}
