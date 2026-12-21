package t10

import (
	"context"
	"testing"
	"time"
)

func TestRunWorkerCancels(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	jobs := make(chan int)
	out := make(chan int, 1)

	done := make(chan error, 1)
	go func() {
		done <- RunWorker(ctx, jobs, out)
	}()

	cancel()
	select {
	case err := <-done:
		if err != context.Canceled {
			t.Fatalf("expected context.Canceled, got %v", err)
		}
	case <-time.After(500 * time.Millisecond):
		t.Fatal("worker did not stop on context cancellation")
	}
}
