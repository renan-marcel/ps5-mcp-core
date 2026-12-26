/*
 * ps5-mcp-core: reusable FreeBSD/PS5 libc shim for PS5 MCP payloads (no_std Rust).
 *
 * Wraps header-dependent BSD/PS5 primitives (sockets, poll, recv_exact, signals,
 * sysctl KERN_PROC_PROC replace-previous, firmware string, arc4random_buf) so
 * every PS5 MCP payload compiled with prospero-clang stays 100% ABI-safe.
 *
 * SPDX-License-Identifier: GPL-3.0-only
 */

#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <ps5/kernel.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <sys/types.h>
#include <sys/user.h>
#include <unistd.h>

static volatile sig_atomic_t g_mcp_stop_requested = 0;

static void on_term_signal(int sig) {
    (void)sig;
    g_mcp_stop_requested = 1;
}

void ps5_mcp_install_signals(void) {
    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_handler = on_term_signal;
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);
}

int ps5_mcp_stop_requested(void) {
    return g_mcp_stop_requested != 0 ? 1 : 0;
}

int ps5_mcp_file_exists(const char *path) {
    struct stat st;
    return stat(path, &st) == 0 ? 1 : 0;
}

void ps5_mcp_random_bytes(uint8_t *buf, size_t len) {
    arc4random_buf(buf, len);
}

int ps5_mcp_tcp_listen(uint16_t port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) {
        return -errno;
    }
    int one = 1;
    (void)setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons(port);
    addr.sin_addr.s_addr = htonl(INADDR_ANY);

    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        int err = errno;
        close(fd);
        return -err;
    }
    if (listen(fd, 16) < 0) {
        int err = errno;
        close(fd);
        return -err;
    }
    return fd;
}

int ps5_mcp_poll_read(int fd, int timeout_ms) {
    struct pollfd pfd;
    pfd.fd = fd;
    pfd.events = POLLIN;
    pfd.revents = 0;
    int rc = poll(&pfd, 1, timeout_ms);
    if (rc < 0) {
        return -errno;
    }
    return rc;
}

int ps5_mcp_accept(int listen_fd) {
    int cfd = accept(listen_fd, NULL, NULL);
    if (cfd < 0) {
        return -errno;
    }
    int one = 1;
    (void)setsockopt(cfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    return cfd;
}

int ps5_mcp_send_all(int fd, const uint8_t *buf, size_t len) {
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = send(fd, buf + sent, len - sent, 0);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -errno;
        }
        if (n == 0) {
            return -EPIPE;
        }
        sent += (size_t)n;
    }
    return 0;
}

int ps5_mcp_recv_exact(int fd, uint8_t *buf, size_t len, int timeout_ms) {
    size_t got = 0;
    while (got < len) {
        int prc = ps5_mcp_poll_read(fd, timeout_ms);
        if (prc == 0) {
            return -ETIMEDOUT;
        }
        if (prc < 0) {
            if (prc == -EINTR) {
                continue;
            }
            return prc;
        }
        ssize_t n = recv(fd, buf + got, len - got, 0);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -errno;
        }
        if (n == 0) {
            return -ECONNRESET;
        }
        got += (size_t)n;
    }
    return 0;
}

int ps5_mcp_recv_byte(int fd, uint8_t *out, int timeout_ms) {
    int prc = ps5_mcp_poll_read(fd, timeout_ms);
    if (prc <= 0) {
        return prc;
    }
    ssize_t n = recv(fd, out, 1, 0);
    if (n < 0) {
        return -errno;
    }
    if (n == 0) {
        return -ECONNRESET;
    }
    return 1;
}

static size_t clamp_snprintf(int n, size_t cap) {
    if (n <= 0 || cap == 0) {
        return 0;
    }
    return (size_t)n < cap ? (size_t)n : cap - 1;
}

size_t ps5_mcp_fw_string(char *out_buf, size_t out_cap) {
    if (!out_buf || out_cap == 0) {
        return 0;
    }
    if (out_cap == 1) {
        out_buf[0] = '\0';
        return 0;
    }

    /*
     * Primary source: PS5_PayloadSDK kernel_get_fw_version() reads the
     * console's PS5 system firmware version (e.g. 0x13600038 -> "FW13.60",
     * 0x14420000 -> "FW14.42"), matching Settings -> System Software.
     */
    uint32_t ver = kernel_get_fw_version();
    if (ver == 0) {
        /* Secondary fallback: kern.sdk_version sysctl (still PS5 FW, never OS release). */
        uint32_t sysctl_ver = 0;
        size_t ver_len = sizeof(sysctl_ver);
        if (sysctlbyname("kern.sdk_version", &sysctl_ver, &ver_len, NULL, 0) == 0 &&
            ver_len >= sizeof(uint32_t) && sysctl_ver != 0) {
            ver = sysctl_ver;
        }
    }
    if (ver != 0) {
        unsigned major = (ver >> 24) & 0xFFU;
        unsigned minor = (ver >> 16) & 0xFFU;
        int n = snprintf(out_buf, out_cap, "FW%02x.%02x", major, minor);
        return clamp_snprintf(n, out_cap);
    }

    /* Do not mix kern.osrelease into firmware; report unavailability explicitly. */
    int n = snprintf(out_buf, out_cap, "unavailable");
    return clamp_snprintf(n, out_cap);
}

void ps5_mcp_replace_previous(const char *comm_prefix) {
    if (!comm_prefix || !comm_prefix[0]) {
        return;
    }
    size_t prefix_len = strlen(comm_prefix);
    pid_t self_pid = getpid();
    int mib[3] = {CTL_KERN, KERN_PROC, KERN_PROC_PROC};
    size_t sz = 0;
    if (sysctl(mib, 3, NULL, &sz, NULL, 0) != 0 || sz == 0) {
        return;
    }
    uint8_t *buf = (uint8_t *)malloc(sz);
    if (!buf) {
        return;
    }
    if (sysctl(mib, 3, buf, &sz, NULL, 0) != 0) {
        free(buf);
        return;
    }
    int signalled = 0;
    size_t off = 0;
    while (off + sizeof(struct kinfo_proc) <= sz) {
        struct kinfo_proc *kp = (struct kinfo_proc *)(buf + off);
        if (kp->ki_structsize <= 0) {
            break;
        }
        if (kp->ki_pid > 1 && kp->ki_pid != self_pid) {
            if (strncmp(kp->ki_comm, comm_prefix, prefix_len) == 0) {
                (void)kill(kp->ki_pid, SIGTERM);
                signalled = 1;
            }
        }
        off += (size_t)kp->ki_structsize;
    }
    free(buf);
    if (signalled) {
        usleep(300000);
    }
}
