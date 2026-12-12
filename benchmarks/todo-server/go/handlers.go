package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"strconv"
)

const maxBodyBytes = 1 << 20

type api struct{ st *store }

// httpError carries a status and a message the client should see.
type httpError struct {
	status int
	msg    string
}

func (e *httpError) Error() string { return e.msg }

func badRequest(format string, args ...any) error {
	return &httpError{http.StatusBadRequest, fmt.Sprintf(format, args...)}
}

// handle adapts a handler that returns (status, body, error) to http.Handler and maps
// errors to the spec's status codes in one place.
func handle(fn func(w http.ResponseWriter, r *http.Request) (int, any, error)) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		status, body, err := fn(w, r)
		if err != nil {
			writeErr(w, r, err)
			return
		}
		if body == nil {
			w.WriteHeader(status)
			return
		}
		writeJSON(w, status, body)
	})
}

func writeErr(w http.ResponseWriter, r *http.Request, err error) {
	var he *httpError
	switch {
	case errors.As(err, &he):
		writeError(w, he.status, he.msg)
	case errors.Is(err, errNotFound):
		writeError(w, http.StatusNotFound, "not found")
	case errors.Is(err, errConflict):
		writeError(w, http.StatusConflict, err.Error())
	case errors.Is(err, errMissingRef):
		writeError(w, http.StatusUnprocessableEntity, err.Error())
	default:
		log.Printf("%s %s: %v", r.Method, r.URL.Path, err)
		writeError(w, http.StatusInternalServerError, "internal error")
	}
}

func writeError(w http.ResponseWriter, status int, msg string) {
	writeJSON(w, status, map[string]string{"error": msg})
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	b, err := json.Marshal(v)
	if err != nil {
		log.Printf("encode response: %v", err)
		status, b = http.StatusInternalServerError, []byte(`{"error":"internal error"}`)
	}
	h := w.Header()
	h.Set("Content-Type", "application/json")
	h.Set("Content-Length", strconv.Itoa(len(b)))
	w.WriteHeader(status)
	w.Write(b)
}

// decode reads a JSON body into dst. Field presence is checked by the caller.
func decode(w http.ResponseWriter, r *http.Request, dst any) error {
	b, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxBodyBytes))
	if err != nil {
		return badRequest("could not read body: %v", err)
	}
	if err := json.Unmarshal(b, dst); err != nil {
		var te *json.UnmarshalTypeError
		if errors.As(err, &te) && te.Field != "" {
			return badRequest("field %q has the wrong type", te.Field)
		}
		return badRequest("body must be a JSON object")
	}
	return nil
}

func requireString(name string, v *string) (string, error) {
	if v == nil {
		return "", badRequest("field %q is required", name)
	}
	if *v == "" {
		return "", badRequest("field %q must not be empty", name)
	}
	return *v, nil
}

func requireInt(name string, v *int64) (int64, error) {
	if v == nil {
		return 0, badRequest("field %q is required", name)
	}
	return *v, nil
}

// parseID accepts only plain decimal positive integers ("+1", "01x" and "0" are rejected).
func parseID(s string) (int64, bool) {
	if s == "" || len(s) > 19 {
		return 0, false
	}
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return 0, false
		}
	}
	n, err := strconv.ParseInt(s, 10, 64)
	return n, err == nil && n > 0
}

func pathID(r *http.Request) (int64, error) {
	id, ok := parseID(r.PathValue("id"))
	if !ok {
		return 0, badRequest("id must be a positive integer")
	}
	return id, nil
}

// queryID returns the optional filter ?name=N, or 0 when it is absent.
func queryID(r *http.Request, name string) (int64, error) {
	q := r.URL.Query()
	if !q.Has(name) {
		return 0, nil
	}
	id, ok := parseID(q.Get(name))
	if !ok {
		return 0, badRequest("%s must be a positive integer", name)
	}
	return id, nil
}

// Users.

type userInput struct {
	Username *string `json:"username"`
}

func (a *api) readUsername(w http.ResponseWriter, r *http.Request) (string, error) {
	var in userInput
	if err := decode(w, r, &in); err != nil {
		return "", err
	}
	return requireString("username", in.Username)
}

func (a *api) createUser(w http.ResponseWriter, r *http.Request) (int, any, error) {
	name, err := a.readUsername(w, r)
	if err != nil {
		return 0, nil, err
	}
	u, err := a.st.CreateUser(name)
	return http.StatusCreated, u, err
}

func (a *api) listUsers(_ http.ResponseWriter, _ *http.Request) (int, any, error) {
	us, err := a.st.ListUsers()
	return http.StatusOK, us, err
}

func (a *api) getUser(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	u, err := a.st.GetUser(id)
	return http.StatusOK, u, err
}

func (a *api) updateUser(w http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	name, err := a.readUsername(w, r)
	if err != nil {
		return 0, nil, err
	}
	u, err := a.st.UpdateUser(id, name)
	return http.StatusOK, u, err
}

func (a *api) deleteUser(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	return http.StatusNoContent, nil, a.st.DeleteUser(id)
}

// Todos.

type todoInput struct {
	OwnerID *int64  `json:"owner_id"`
	Title   *string `json:"title"`
	Body    *string `json:"body"`
}

func (a *api) createTodo(w http.ResponseWriter, r *http.Request) (int, any, error) {
	var in todoInput
	if err := decode(w, r, &in); err != nil {
		return 0, nil, err
	}
	owner, err := requireInt("owner_id", in.OwnerID)
	if err != nil {
		return 0, nil, err
	}
	title, body, err := titleAndBody(in)
	if err != nil {
		return 0, nil, err
	}
	t, err := a.st.CreateTodo(owner, title, body)
	return http.StatusCreated, t, err
}

func titleAndBody(in todoInput) (string, string, error) {
	title, err := requireString("title", in.Title)
	if err != nil {
		return "", "", err
	}
	body, err := requireString("body", in.Body)
	return title, body, err
}

func (a *api) listTodos(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	owner, err := queryID(r, "owner_id")
	if err != nil {
		return 0, nil, err
	}
	ts, err := a.st.ListTodos(owner)
	return http.StatusOK, ts, err
}

func (a *api) getTodo(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	t, err := a.st.GetTodo(id)
	return http.StatusOK, t, err
}

func (a *api) updateTodo(w http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	var in todoInput
	if err := decode(w, r, &in); err != nil {
		return 0, nil, err
	}
	title, body, err := titleAndBody(in)
	if err != nil {
		return 0, nil, err
	}
	t, err := a.st.UpdateTodo(id, title, body)
	return http.StatusOK, t, err
}

func (a *api) deleteTodo(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	return http.StatusNoContent, nil, a.st.DeleteTodo(id)
}

// Comments.

type commentInput struct {
	OwnerID *int64  `json:"owner_id"`
	TodoID  *int64  `json:"todo_id"`
	Body    *string `json:"body"`
}

func (a *api) createComment(w http.ResponseWriter, r *http.Request) (int, any, error) {
	var in commentInput
	if err := decode(w, r, &in); err != nil {
		return 0, nil, err
	}
	owner, err := requireInt("owner_id", in.OwnerID)
	if err != nil {
		return 0, nil, err
	}
	todoID, err := requireInt("todo_id", in.TodoID)
	if err != nil {
		return 0, nil, err
	}
	body, err := requireString("body", in.Body)
	if err != nil {
		return 0, nil, err
	}
	c, err := a.st.CreateComment(owner, todoID, body)
	return http.StatusCreated, c, err
}

func (a *api) listComments(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	todoID, err := queryID(r, "todo_id")
	if err != nil {
		return 0, nil, err
	}
	cs, err := a.st.ListComments(todoID)
	return http.StatusOK, cs, err
}

func (a *api) getComment(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	c, err := a.st.GetComment(id)
	return http.StatusOK, c, err
}

func (a *api) updateComment(w http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	var in commentInput
	if err := decode(w, r, &in); err != nil {
		return 0, nil, err
	}
	body, err := requireString("body", in.Body)
	if err != nil {
		return 0, nil, err
	}
	c, err := a.st.UpdateComment(id, body)
	return http.StatusOK, c, err
}

func (a *api) deleteComment(_ http.ResponseWriter, r *http.Request) (int, any, error) {
	id, err := pathID(r)
	if err != nil {
		return 0, nil, err
	}
	return http.StatusNoContent, nil, a.st.DeleteComment(id)
}
