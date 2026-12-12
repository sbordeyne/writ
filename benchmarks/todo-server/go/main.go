// Command todo-server serves the todo API described in ../SPEC.md over SQLite.
package main

import (
	"context"
	"errors"
	"log"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"
)

func main() {
	if err := run(); err != nil {
		log.Fatal(err)
	}
}

func run() error {
	port := envOr("PORT", "8080")
	dbPath := envOr("DB_PATH", "/data/todo.db")

	st, err := openStore(dbPath)
	if err != nil {
		return err
	}
	defer st.Close()

	srv := &http.Server{
		Addr:              "0.0.0.0:" + port,
		Handler:           newRouter(&api{st: st}),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      15 * time.Second,
		IdleTimeout:       60 * time.Second,
	}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	errc := make(chan error, 1)
	go func() { errc <- srv.ListenAndServe() }()
	log.Printf("listening on %s, db %s", srv.Addr, dbPath)

	select {
	case err := <-errc:
		return err
	case <-ctx.Done():
	}
	shutdownCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := srv.Shutdown(shutdownCtx); err != nil && !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}

func envOr(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}

func newRouter(a *api) http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", func(w http.ResponseWriter, _ *http.Request) {
		writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
	})

	mux.Handle("POST /users", handle(a.createUser))
	mux.Handle("GET /users", handle(a.listUsers))
	mux.Handle("GET /users/{id}", handle(a.getUser))
	mux.Handle("PUT /users/{id}", handle(a.updateUser))
	mux.Handle("DELETE /users/{id}", handle(a.deleteUser))

	mux.Handle("POST /todos", handle(a.createTodo))
	mux.Handle("GET /todos", handle(a.listTodos))
	mux.Handle("GET /todos/{id}", handle(a.getTodo))
	mux.Handle("PUT /todos/{id}", handle(a.updateTodo))
	mux.Handle("DELETE /todos/{id}", handle(a.deleteTodo))

	mux.Handle("POST /comments", handle(a.createComment))
	mux.Handle("GET /comments", handle(a.listComments))
	mux.Handle("GET /comments/{id}", handle(a.getComment))
	mux.Handle("PUT /comments/{id}", handle(a.updateComment))
	mux.Handle("DELETE /comments/{id}", handle(a.deleteComment))

	// Method-less patterns are less specific than the ones above, so they only catch
	// wrong methods; ServeMux's own 404/405 replies are plain text, the spec wants JSON.
	mux.Handle("/health", methodNotAllowed("GET"))
	for _, res := range []string{"/users", "/todos", "/comments"} {
		mux.Handle(res, methodNotAllowed("GET, POST"))
		mux.Handle(res+"/{id}", methodNotAllowed("GET, PUT, DELETE"))
	}
	mux.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) {
		writeError(w, http.StatusNotFound, "not found")
	})
	return mux
}

func methodNotAllowed(allow string) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Allow", allow)
		writeError(w, http.StatusMethodNotAllowed, "method not allowed")
	})
}
