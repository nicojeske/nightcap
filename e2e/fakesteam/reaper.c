// Stub of Steam's ubuntu12_32/reaper: `reaper SteamLaunch AppId=<id> [Install=1] -- <cmd...>`.
// Like the real one it stays the parent of the game (a child subreaper, so
// orphaned descendants stay below it) and exits when the last one is gone.
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
  int i = 1;
  while (i < argc && strcmp(argv[i], "--")) i++;
  if (i + 1 >= argc) { fprintf(stderr, "usage: reaper SteamLaunch AppId=<id> -- <cmd...>\n"); return 2; }
  prctl(PR_SET_CHILD_SUBREAPER, 1);
  pid_t game = fork();
  if (game == 0) { execvp(argv[i + 1], argv + i + 1); perror("exec"); _exit(127); }
  int st, code = 0;
  pid_t p;
  while ((p = wait(&st)) > 0 || errno == EINTR)
    if (p == game) code = WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st);
  return code;
}
