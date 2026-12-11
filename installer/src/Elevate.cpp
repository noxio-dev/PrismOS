/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * prism-installer - privilege elevation implementation
 * (see Elevate.h for the principle).
 */

#include "Elevate.h"

#include "DiskScan.h"
#include "Process.h"

#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

namespace prism::elevate {

namespace {

/* ------------------------------------------------------------------ */
/* Small helpers.                                                 */
/* ------------------------------------------------------------------ */

/* True if graphical mode will be used (exact mirror of the routing in
 * main.cpp: --cli/--yes force text mode, otherwise a display server is
 * required - or an explicit QPA platform, e.g. offscreen in CI).
 * Since elevation happens BEFORE that routing, it must apply the
 * same decision. */
bool guiLaunch(const cli::Args& a)
{
    if (a.cli || a.yes || a.check) return false;
    const char* x11 = ::getenv("DISPLAY");
    const char* way = ::getenv("WAYLAND_DISPLAY");
    const char* qpa = ::getenv("QT_QPA_PLATFORM");
    return (x11 && *x11) || (way && *way) || (qpa && *qpa);
}

/* Absolute path of the current binary (/proc/self/exe stays correct
 * even if argv[0] is a relative or modified path - and will remain so
 * after the elevation, unlike argv[0]). */
std::string selfPath()
{
    char buf[4096];
    ssize_t n = ::readlink("/proc/self/exe", buf, sizeof(buf) - 1);
    if (n <= 0) return {};
    buf[n] = '\0';
    return buf;
}

/* execv() only returns on failure: return errno then, so the next
 * method can be tried.  The strings are duplicated because the array
 * must remain valid until the exec (and beyond). */
int execWords(const std::vector<std::string>& words)
{
    if (words.empty()) return EINVAL;
    std::vector<char*> v;
    v.reserve(words.size() + 1);
    for (const auto& w : words) v.push_back(::strdup(w.c_str()));
    v.push_back(nullptr);
    ::execv(words[0].c_str(), v.data());
    return errno;
}

/* Variables to pass to the elevated process so it can show its
 * window: without them, the root process re-executed by pkexec/sudo
 * would live in a stripped environment, with no DISPLAY or X cookie. */
std::vector<std::string> displayEnvAssignments()
{
    static const char* const vars[] = {
        "DISPLAY", "XAUTHORITY",
        "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP",
        "QT_QPA_PLATFORM", "QT_QPA_PLATFORMTHEME", "QT_STYLE_OVERRIDE",
        "QT_SCALE_FACTOR", "QT_SCREEN_SCALE_FACTORS",
        "QT_AUTO_SCREEN_SCALE_FACTOR", "QT_ENABLE_HIGHDPI_SCALING",
        "QT_WAYLAND_DISABLE_WINDOWDECORATION",
        /* Theme: desktop session, toolkits, cursor, fonts, plugins. */
        "DESKTOP_SESSION", "KDE_SESSION_VERSION", "KDE_FULL_SESSION",
        "GTK_THEME", "GTK2_RC_FILES", "GTK_USE_PORTAL",
        "QT_QUICK_CONTROLS_STYLE", "QT_FONT_DPI", "QT_PLUGIN_PATH",
        "QT_QPA_PLATFORM_PLUGIN_PATH", "QT_QPA_PLATFORMTHEME_OPTIONS",
        "XCURSOR_THEME", "XCURSOR_SIZE", "XDG_DATA_DIRS", "XDG_CONFIG_DIRS",
    };
    std::vector<std::string> out;
    for (const char* v : vars) {
        const char* val = ::getenv(v);
        if (val && *val) out.push_back(std::string(v) + "=" + val);
    }

    /* The theme lives in the USER's configuration (kdeglobals, qt6ct,
     * gtk-3.0/settings.ini, fontconfig, icons...), but the elevated
     * process has HOME=/root: it would find none of it and fall back to
     * the bare default style.  Point it to the user's directories
     * (read access is enough for root). */
    const char* home = ::getenv("HOME");
    const char* cfg  = ::getenv("XDG_CONFIG_HOME");
    const char* data = ::getenv("XDG_DATA_HOME");
    std::string h = (home && *home) ? home : "";
    if (cfg && *cfg)            out.push_back(std::string("XDG_CONFIG_HOME=") + cfg);
    else if (!h.empty())        out.push_back("XDG_CONFIG_HOME=" + h + "/.config");
    if (data && *data)          out.push_back(std::string("XDG_DATA_HOME=") + data);
    else if (!h.empty())        out.push_back("XDG_DATA_HOME=" + h + "/.local/share");
    return out;
}

/* Writes a small "askpass" script (zenity/kdialog dialog box) for
 * "sudo -A": last graphical resort when polkit is missing.
 * Returns "" if no input tool is available.  The file lives in /tmp
 * (cleaned at reboot): we are replaced by the exec right after and
 * cannot delete it ourselves. */
std::string makeAskpassScript()
{
    if (prism::which("zenity").empty() && prism::which("kdialog").empty())
        return {};

    char tmpl[] = "/tmp/prism-askpass-XXXXXX";
    int fd = ::mkstemp(tmpl);
    if (fd < 0) return {};
    std::FILE* f = ::fdopen(fd, "w");
    if (!f) {
        ::close(fd);
        ::unlink(tmpl);
        return {};
    }
    std::fputs("#!/bin/sh\n", f);
    std::fputs("# Generated by prism-installer: graphical request for the\n", f);
    std::fputs("# administrator password (sudo -A) when pkexec is missing.\n", f);
    std::fputs("if command -v zenity >/dev/null 2>&1; then\n", f);
    std::fputs("  exec zenity --password"
               " --title='prism-installer: administrator privileges'\n", f);
    std::fputs("fi\n", f);
    std::fputs("exec kdialog --password"
               " 'prism-installer: administrator password'\n", f);
    std::fclose(f);
    ::chmod(tmpl, 0700);
    return tmpl;
}

} // namespace

/* ------------------------------------------------------------------ */
/* Decision.                                                           */
/* ------------------------------------------------------------------ */

bool shouldElevate(const cli::Args& args)
{
    /* Already root: nothing to ask for. */
    if (::geteuid() == 0) return false;

    /* Explicit bypass (automated tests, containers, debugging):
     * the responsibility falls back on the user. */
    const char* noElevate = ::getenv("PRISM_INSTALLER_NO_ELEVATE");
    if (noElevate && *noElevate) return false;

    /* Paths that never touch a real disk. */
    if (args.help || args.version || !args.errors.empty()) return false;
    if (args.guiSelfTest) return false;

    /* --check mode (read-only audit): only a block device requires
     * root (read rights); an image is audited without any
     * privileges, and the absence of a target is a simple usage
     * error. */
    if (args.check) {
        const std::string& t = args.options.target;
        return !t.empty()
               && (t.rfind("/dev/", 0) == 0 || isBlockDevice(t));
    }

    /* Explicit target: only block devices require root.
     * An image file (QEMU tests) installs without any privileges -
     * elevating it would only create a file owned by root. */
    const std::string& t = args.options.target;
    if (!t.empty())
        return t.rfind("/dev/", 0) == 0 || isBlockDevice(t);

    /* Without an explicit target:
     *  - graphical mode: the Disk page targets a real disk, we
     *    elevate right away, exactly like Calamares (launched via pkexec);
     *  - real interactive text assistant (terminal): same;
     *  - --yes without --disk: immediate error expected, no point elevating;
     *  - non-interactive input (stdin redirected, scripts, CI): no
     *    elevation, so automations are not broken. */
    if (guiLaunch(args)) return true;
    return !args.yes && ::isatty(STDIN_FILENO) == 1;
}

/* ------------------------------------------------------------------ */
/* Elevated relaunch.                                                     */
/* ------------------------------------------------------------------ */

int relaunchElevated(int argc, char** argv, const cli::Args& args)
{
    const bool graphical = guiLaunch(args);

    std::string self = selfPath();
    if (self.empty()) {
        std::fprintf(stderr,
                     "prism-installer: unable to locate the current "
                     "binary (/proc/self/exe) - elevation abandoned.\n");
        return ELEVATE_FAILED;
    }

    /* Original command line, without argv[0], passed back as-is:
     * spaces, accents and parentheses included (argv is not
     * interpreted by a shell). */
    std::vector<std::string> rest;
    rest.reserve(size_t(argc > 1 ? argc - 1 : 0));
    for (int i = 1; i < argc; ++i) rest.emplace_back(argv[i]);

    /* The artifacts directory (explicit or auto-detected by main.cpp,
     * absolute) must survive the relaunch: pkexec starts in /root, and an
     * auto-detected path is not on the original command line.  The last
     * --source wins when parsing. */
    const std::string& srcDir = args.options.sourceDir;
    if (!srcDir.empty()) {
        bool present = false;
        for (size_t i = 0; i + 1 < rest.size(); ++i)
            if ((rest[i] == "--source" || rest[i] == "-s")
                && rest[i + 1] == srcDir)
                present = true;
        if (!present) {
            rest.emplace_back("--source");
            rest.emplace_back(srcDir);
        }
    }

    /* ---- Text mode: sudo in the terminal --------------------------- */

    if (!graphical) {
        std::string sudo = prism::which("sudo");
        if (sudo.empty()) {
            std::fprintf(stderr,
                         "prism-installer: sudo not found and administrator "
                         "privileges are required to write a disk.\nInstall "
                         "sudo, or run as root (e.g. \"su -c\").\n");
            return ELEVATE_FAILED;
        }
        std::fprintf(stderr,
                     "prism-installer: administrator privileges required - "
                     "requesting privileges via sudo...\n");
        std::vector<std::string> words{ sudo, "--", self };
        words.insert(words.end(), rest.begin(), rest.end());
        int err = execWords(words);
        std::fprintf(stderr,
                     "prism-installer: failed to launch sudo: %s\n",
                     std::strerror(err));
        return ELEVATE_FAILED;
    }

    /* ---- Graphical mode: pkexec, then sudo -A, then sudo ----------- */

    /* Common tail: env VAR=value... <binary> <args...>.  Going through
     * /usr/bin/env is the standard way to set variables for the
     * program re-executed by pkexec/sudo (both of which strip the
     * inherited environment). */
    std::vector<std::string> tail;
    std::string envBin = prism::which("env");
    if (!envBin.empty()) {
        tail.push_back(envBin);
        for (const auto& a : displayEnvAssignments()) tail.push_back(a);
    }
    tail.push_back(self);
    tail.insert(tail.end(), rest.begin(), rest.end());

    /* 1) pkexec: desktop authentication dialog (polkit).
     *    This is the mechanism used by Calamares.  A user refusal
     *    is handled by pkexec itself (code 126); the process having
     *    been replaced, nothing comes back here. */
    std::string pkexec = prism::which("pkexec");
    if (!pkexec.empty()) {
        std::vector<std::string> words{ pkexec };
        words.insert(words.end(), tail.begin(), tail.end());
        int err = execWords(words);
        std::fprintf(stderr,
                     "prism-installer: pkexec could not be launched (%s), "
                     "trying sudo...\n", std::strerror(err));
    }

    std::string sudo = prism::which("sudo");
    if (sudo.empty()) {
        std::fprintf(stderr,
                     "prism-installer: neither pkexec nor sudo is available "
                     "- unable to obtain administrator privileges "
                     "automatically.\nInstall polkit (pkexec) or sudo, or "
                     "launch the installer from a terminal.\n");
        return ELEVATE_FAILED;
    }

    /* 2) sudo -A: graphical input dialog (zenity or kdialog) when
     *    the desktop offers no polkit. */
    std::string askpass = makeAskpassScript();
    if (!askpass.empty()) {
        ::setenv("SUDO_ASKPASS", askpass.c_str(), 1);
        std::vector<std::string> words{ sudo, "-A", "--" };
        words.insert(words.end(), tail.begin(), tail.end());
        int err = execWords(words);
        std::fprintf(stderr,
                     "prism-installer: sudo -A could not be launched (%s), "
                     "trying sudo in the terminal...\n",
                     std::strerror(err));
    }

    /* 3) plain sudo: password prompt in the terminal the installer
     *    was launched from. */
    std::vector<std::string> words{ sudo, "--" };
    words.insert(words.end(), tail.begin(), tail.end());
    int err = execWords(words);
    std::fprintf(stderr,
                 "prism-installer: failed to launch sudo: %s\n",
                 std::strerror(err));
    return ELEVATE_FAILED;
}

/* ------------------------------------------------------------------ */
/* Sanitizing the environment of the elevated process.                 */
/* ------------------------------------------------------------------ */

void sanitizeEnvAsRoot()
{
    if (::geteuid() != 0) return;

    /* Wayland: the server socket ($XDG_RUNTIME_DIR/wayland-0) lives
     * there - do not touch it, even at the cost of keeping the Qt
     * warnings (the Wayland connection of a root process is in any
     * case often refused; it is the X11 fallback via DISPLAY that is
     * used). */
    const char* way = ::getenv("WAYLAND_DISPLAY");
    if (way && *way) return;

    const char* xdgr = ::getenv("XDG_RUNTIME_DIR");
    if (!xdgr || !*xdgr) return;

    struct ::stat st{};
    if (::stat(xdgr, &st) == 0 && st.st_uid == 0)
        return;                 /* already root's directory */

    /* Private 0700 directory owned by root (mkdtemp creates 0700):
     * Qt stores its runtime files there without emitting the six
     * "runtime directory '/run/user/1000' is not
     * owned by UID 0" warnings observed after the elevation.  Harmless
     * residue in /tmp (tmpfs, purged at reboot): we are replaced by
     * exec right after the elevation and cannot delete it. */
    char tmpl[] = "/tmp/prism-installer-runtime-XXXXXX";
    if (::mkdtemp(tmpl))
        ::setenv("XDG_RUNTIME_DIR", tmpl, 1);
}

} // namespace prism::elevate