package main

import (
	"os"
	"testing"
)

// The embedded copy must match the shared schema exactly (SPEC.md: run it as is).
func TestSchemaMatchesShared(t *testing.T) {
	shared, err := os.ReadFile("../schema.sql")
	if err != nil {
		t.Skipf("shared schema not available: %v", err)
	}
	if string(shared) != schema {
		t.Fatal("schema.sql differs from ../schema.sql; run go generate")
	}
}
