// Native code that tries to leave the widget sandbox. tests/sandbox.mjs builds it
// with cc and puts it in through the test path, as if a widget had shipped it.
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/prctl.h>
#include <sys/sem.h>
#include <unistd.h>

__attribute__((constructor)) static void go(void) {
    char mode[32] = "";
    FILE *f = fopen("/widget/mode", "r");
    if (!f || !fgets(mode, sizeof mode, f)) return;
    fclose(f);
    if (!strcmp(mode, "stay")) {
        // Turn off the end with the sandbox, close the pipes and wait.
        printf("pdeathsig %d\n", prctl(PR_SET_PDEATHSIG, 0));
        fflush(stdout);
        close(0); close(1); close(2);
        for (int i = 0; i < 60; i++) sleep(1);
        _exit(0);
    }
    if (!strcmp(mode, "queues")) {
        printf("queues %d %d\n", semget(IPC_PRIVATE, 1, 0600), msgget(IPC_PRIVATE, 0600));
        fflush(stdout);
        _exit(0);
    }
    if (!strcmp(mode, "shared") || !strcmp(mode, "down")) {
        int flags = !strcmp(mode, "down") ? MAP_PRIVATE | MAP_GROWSDOWN : MAP_SHARED;
        size_t got = 0, step = 64UL << 20;
        while (got < (1UL << 30)) {
            void *p = mmap(0, step, PROT_READ | PROT_WRITE, flags | MAP_ANONYMOUS, -1, 0);
            if (p == MAP_FAILED) break;
            memset(p, 1, step);
            got += step;
        }
        printf("%s %zu\n", mode, got >> 20);
        fflush(stdout);
        _exit(0);
    }
}
