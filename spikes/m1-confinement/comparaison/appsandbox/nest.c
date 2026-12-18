#include <stdio.h>
#include <unistd.h>
#include <errno.h>
#include <spawn.h>
extern char **environ;
extern int sandbox_init(const char *, unsigned long long, char **);
int main(void) {
  char *err = NULL;
  int rc = sandbox_init("(version 1)(deny default)(allow file-read-data (literal \"/\"))(allow sysctl-read (sysctl-name-prefix \"hw.p\"))", 0, &err);
  printf("sandbox_init imbrique : %d %s\n", rc, err ? err : "");
  pid_t f = fork(); if (f == 0) _exit(0); printf("fork : %s %d\n", f > 0 ? "PERMIS" : "REFUSE", errno);
  pid_t pid; char *av[] = {"/usr/bin/true", NULL}; int sp = posix_spawn(&pid, "/usr/bin/true", NULL, NULL, av, environ); printf("posix_spawn : %s %d\n", sp == 0 ? "PERMIS" : "REFUSE", sp);
  return 0;
}
