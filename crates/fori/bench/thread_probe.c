/* Control for process-wide instruction counters. Only the worker threads
 * execute the measured loop. The main thread does the same work each time. */
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>

static void *work(void *arg) {
    unsigned iterations = *(unsigned *)arg;
    volatile uint32_t state = 1;
    for (unsigned i = 0; i < iterations; ++i)
        state = state * 1664525u + 1013904223u;
    return NULL;
}

int main(int argc, char **argv) {
    pthread_t workers[4];
    unsigned iterations[4];
    if (argc != 2)
        return 2;
    int active = atoi(argv[1]);
    if (active != 0 && active != 1 && active != 4)
        return 2;
    for (int i = 0; i < 4; ++i) {
        iterations[i] = i < active ? 10000000u : 0;
        if (pthread_create(&workers[i], NULL, work, &iterations[i]))
            return 1;
    }
    for (int i = 0; i < 4; ++i)
        if (pthread_join(workers[i], NULL))
            return 1;
    return 0;
}
