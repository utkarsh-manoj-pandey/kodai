package t10

import "context"

func RunWorker(ctx context.Context, jobs <-chan int, out chan<- int) error {
	for v := range jobs {
		out <- v * 2
	}
	return nil
}
