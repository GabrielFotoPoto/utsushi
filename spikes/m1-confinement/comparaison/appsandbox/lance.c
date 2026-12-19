/* Lanceur de la sonde App Sandbox : constate le confinement de l'exterieur (sandbox_check sur le PID du fils,
 * vivant et non attendu) avant de liberer la sonde, et mesure le meme intervalle que la voie Seatbelt : du
 * lancement a la preuve. */
#include <spawn.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
#include <sys/wait.h>
#include <signal.h>
extern char **environ;
extern int sandbox_check(pid_t, const char *, int, ...);
int main(int argc, char **argv) {
  int in[2], out[2];
  if (pipe(in) || pipe(out)) return 1;
  posix_spawn_file_actions_t fa;
  posix_spawn_file_actions_init(&fa);
  posix_spawn_file_actions_adddup2(&fa, in[0], 0);
  posix_spawn_file_actions_adddup2(&fa, out[1], 1);
  posix_spawn_file_actions_addclose(&fa, in[1]);
  posix_spawn_file_actions_addclose(&fa, out[0]);
  struct timespec t0, t1;
  clock_gettime(CLOCK_MONOTONIC, &t0);
  pid_t pid;
  if (posix_spawn(&pid, argv[1], &fa, NULL, argv + 1, environ)) return 2;
  close(in[0]); close(out[1]);
  char line[16] = {0};
  int n = (int)read(out[0], line, sizeof line - 1);
  int proof = sandbox_check(pid, NULL, 0);
  clock_gettime(CLOCK_MONOTONIC, &t1);
  printf("lanceur : pret=%s preuve exterieure=%d en %.1f ms\n", n > 0 ? "oui" : "non", proof,
         (t1.tv_sec - t0.tv_sec) * 1e3 + (t1.tv_nsec - t0.tv_nsec) / 1e6);
  fflush(stdout);
  if (proof != 1) { kill(pid, 9); waitpid(pid, NULL, 0); return 3; }
  if (write(in[1], "g", 1) != 1) return 4;
  char buf[512];
  while ((n = (int)read(out[0], buf, sizeof buf)) > 0) fwrite(buf, 1, n, stdout);
  int status; waitpid(pid, &status, 0);
  return 0;
}
