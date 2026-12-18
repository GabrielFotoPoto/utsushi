#include <stdio.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include <spawn.h>
#include <signal.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <servers/bootstrap.h>
#include <mach/mach.h>
extern char **environ;
extern int sandbox_check(pid_t, const char *, int, ...);
static void r(const char *n, int ok, int e){ printf("%s %s %d\n", n, ok ? "PERMIS" : "REFUSE", e); }
int main(int argc, char **argv) {
  /* argv : fichier temporaire, port TCP, PID d'un autre processus, fichier hors du dossier temporaire. */
  const char *file = argv[1], *home = getenv("HOME_REEL");
  /* Pret : le lanceur constate le confinement de l'exterieur, puis libere la sonde par un octet sur l'entree. */
  printf("PRET\n"); fflush(stdout);
  char go; if (read(0, &go, 1) != 1) return 9;
  int fd = open(file, O_RDONLY); r("ouvrir-par-chemin-temporaire", fd >= 0, errno);
  if (argc > 4) { int o = open(argv[4], O_RDONLY); r("ouvrir-par-chemin-hors-temporaire", o >= 0, errno); }
  char p[1024]; snprintf(p, sizeof p, "%s/Library/Preferences/.GlobalPreferences.plist", home ? home : "/Users");
  int h = open(p, O_RDONLY); r("fichier-personnel", h >= 0, errno);
  int s = socket(AF_INET, SOCK_STREAM, 0); struct sockaddr_in a = {sizeof a, AF_INET, htons(atoi(argv[2]))}; a.sin_addr.s_addr = inet_addr("127.0.0.1");
  int c = s >= 0 ? connect(s, (void*)&a, sizeof a) : -1; r("tcp", c == 0, errno);
  pid_t pid; char *av[] = {"/usr/bin/true", NULL}; int sp = posix_spawn(&pid, "/usr/bin/true", NULL, NULL, av, environ); r("posix-spawn", sp == 0, sp);
  pid_t f = fork(); if (f == 0) _exit(0); r("fork", f > 0, errno);
  mach_port_t port; kern_return_t kr = bootstrap_look_up(bootstrap_port, "com.apple.coreservices.launchservicesd", &port); r("service-mach-launchservices", kr == 0, kr);
  int k = kill(atoi(argv[3]), 0); r("signal-autre-processus", k == 0, errno);
  return 0;
}
