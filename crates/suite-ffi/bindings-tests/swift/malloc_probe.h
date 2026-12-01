#ifndef MALLOC_PROBE_H
#define MALLOC_PROBE_H

// Starts counting allocations of the calling thread.
void malloc_probe_start(void);
// Stops and returns the count.
unsigned long malloc_probe_stop(void);
// One malloc + free the optimizer cannot remove (the probe's positive control).
void malloc_probe_control(void);

#endif
