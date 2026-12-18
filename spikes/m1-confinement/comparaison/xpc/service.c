#include <xpc/xpc.h>
#include <unistd.h>
#include <signal.h>
#include <stdio.h>
extern int sandbox_check(pid_t, const char *, int, ...);
static void peer(xpc_connection_t c) {
  xpc_connection_set_event_handler(c, ^(xpc_object_t m) {
    if (xpc_get_type(m) != XPC_TYPE_DICTIONARY) return;
    xpc_object_t r = xpc_dictionary_create_reply(m);
    xpc_dictionary_set_int64(r, "pid", getpid());
    xpc_dictionary_set_int64(r, "confine", sandbox_check(getpid(), NULL, 0));
    if (xpc_dictionary_get_bool(m, "obstine")) { signal(SIGTERM, SIG_IGN); signal(SIGHUP, SIG_IGN); }
    xpc_connection_send_message(c, r);
  });
  xpc_connection_resume(c);
}
int main(void) { xpc_main(peer); }
