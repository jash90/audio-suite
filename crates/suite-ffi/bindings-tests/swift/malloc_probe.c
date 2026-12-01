// Counts malloc-family allocations made by one thread, through libmalloc's
// `malloc_logger` hook (the hook MallocStackLogging uses). Host test only.
#include "malloc_probe.h"

#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>

typedef void(malloc_logger_t)(uint32_t type, uintptr_t arg1, uintptr_t arg2, uintptr_t arg3, uintptr_t result,
                              uint32_t num_hot_frames_to_skip);
extern malloc_logger_t *malloc_logger;

// libmalloc's MALLOC_LOG_TYPE_ALLOCATE.
#define LOG_TYPE_ALLOCATE 2

static pthread_t watched;
static atomic_int active;
static atomic_ulong count;

static void logger(uint32_t type, uintptr_t arg1, uintptr_t arg2, uintptr_t arg3, uintptr_t result, uint32_t skip) {
    (void)arg1;
    (void)arg2;
    (void)arg3;
    (void)result;
    (void)skip;
    if (atomic_load(&active) && (type & LOG_TYPE_ALLOCATE) && pthread_equal(pthread_self(), watched)) {
        atomic_fetch_add(&count, 1);
    }
}

void malloc_probe_start(void) {
    watched = pthread_self();
    atomic_store(&count, 0);
    malloc_logger = logger;
    atomic_store(&active, 1);
}

unsigned long malloc_probe_stop(void) {
    atomic_store(&active, 0);
    malloc_logger = 0;
    return atomic_load(&count);
}

#include <stdlib.h>

static void *volatile control_sink;

void malloc_probe_control(void) {
    control_sink = malloc(64);
    free(control_sink);
    control_sink = 0;
}
