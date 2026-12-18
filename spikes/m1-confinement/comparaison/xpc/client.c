#include <xpc/xpc.h>
#include <stdio.h>
#include <unistd.h>
#include <time.h>
int main(void) {
  struct timespec t0, t1; clock_gettime(CLOCK_MONOTONIC, &t0);
  xpc_connection_t c = xpc_connection_create("fr.utsushi.spike-m1.xpctest", NULL);
  xpc_connection_set_event_handler(c, ^(xpc_object_t e) {});
  xpc_connection_resume(c);
  xpc_object_t m = xpc_dictionary_create(NULL, NULL, 0);
  xpc_dictionary_set_bool(m, "obstine", true);
  xpc_object_t r = xpc_connection_send_message_with_reply_sync(c, m);
  clock_gettime(CLOCK_MONOTONIC, &t1);
  if (xpc_get_type(r) != XPC_TYPE_DICTIONARY) { printf("ERREUR %s\n", xpc_copy_description(r)); return 1; }
  printf("SERVICE %lld CONFINE %lld CLIENT %d MS %.1f\n", xpc_dictionary_get_int64(r, "pid"), xpc_dictionary_get_int64(r, "confine"), getpid(),
         (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
  fflush(stdout);
  sleep(60);
}
