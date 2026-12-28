/* glibc 2.39's pthread_detach (x86-64 only) with 1 ms between its two steps:
 * a node that lets go of a thread which may end at once dies of SIGSEGV
 * within seconds (crates/nadb-store/src/threads.rs).
 *   gcc -shared -fPIC -O1 -o gap.so scripts/thread-gap.c
 *   GLIBC_TUNABLES=glibc.pthread.stack_cache_size=0 LD_PRELOAD=./gap.so nadb serve ...
 * then many short reads of a table of 100,000 rows, each on a new connection. */
#define _GNU_SOURCE
#include <time.h>
#include <pthread.h>
#include <unistd.h>
#include <signal.h>
int pthread_detach(pthread_t th) {
  char *p = (char *)th; void *none = 0;
  if (!__atomic_compare_exchange_n((void **)(p + 0x620), &none, p, 0, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST)) return 22;
  struct timespec t = {0, 1000000}; nanosleep(&t, 0);
  volatile char c = p[0x308]; (void)c; /* (glibc frees the block if it had ended before: left out, it leaks) */
  return 0;
}
