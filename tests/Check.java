// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// What java_test.py runs on PrismOS.  Throws on the first thing that is wrong.

import java.io.*;
import java.net.*;
import java.net.http.*;
import java.nio.channels.*;
import java.nio.file.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.stream.*;

public class Check {
    sealed interface Shape permits Circle, Square {}
    record Circle(double r) implements Shape {}
    record Square(double a) implements Shape {}

    static void want(String what, boolean ok) {
        System.out.println((ok ? "ok    " : "WRONG ") + what);
        if (!ok) throw new AssertionError(what);
    }

    static long mix(long x) {               // hot: C1, then C2
        for (int i = 0; i < 100; i++) x = x * 6364136223846793005L + 1442695040888963407L ^ (x >>> 17);
        return x;
    }

    static void language() {
        String s = Stream.of(new Circle(1), new Square(2)).map(Object::toString).collect(Collectors.joining(","));
        want("records, lambdas", s.equals("Circle[r=1.0],Square[a=2.0]"));
        String nothing = null;
        try { nothing.length(); want("null", false); } catch (NullPointerException e) { want("null pointer", true); }
        try { deep(0); } catch (StackOverflowError e) { want("stack overflow, and back", true); }
        want("floating point", Math.abs(Math.sin(1) - 0.8414709848078965) < 1e-15 && String.format(Locale.ROOT, "%.3f", Math.PI).equals("3.142"));
    }

    static int deep(int n) { return deep(n + 1) + 1; }

    static void compilers() {
        long t = System.nanoTime(), x = 1;
        for (int i = 0; i < 2_000_000; i++) x = mix(x);
        System.out.println("      200 million rounds: " + (System.nanoTime() - t) / 1_000_000 + " ms");
        want("compiled code", x == -1 || x != 0);
        int nulls = 0;
        String[] a = {"a", null};
        for (int i = 0; i < 100_000; i++) try { a[i & 1].length(); } catch (NullPointerException e) { nulls++; }
        want("null checks in compiled code", nulls == 50_000);
    }

    static void threads() throws Exception {
        ExecutorService pool = Executors.newFixedThreadPool(32);
        List<Future<Long>> all = new ArrayList<>();
        for (int i = 1; i <= 200; i++) { long n = i; all.add(pool.submit(() -> LongStream.rangeClosed(1, n * 1000).sum())); }
        long sum = 0;
        for (Future<Long> f : all) sum += f.get();
        pool.shutdown();
        want("32 threads, 200 tasks", pool.awaitTermination(10, TimeUnit.SECONDS) && sum == 1_343_360_050_000L);
        long t = System.nanoTime();
        Thread.sleep(50);
        long ms = (System.nanoTime() - t) / 1_000_000;
        want("sleep 50 ms: " + ms, ms >= 50 && ms < 100);
        Object lock = new Object();
        t = System.nanoTime();
        synchronized (lock) { lock.wait(200); }
        ms = (System.nanoTime() - t) / 1_000_000;
        want("wait 200 ms: " + ms, ms >= 199 && ms < 300);
        Thread th = new Thread(() -> { try { Thread.sleep(60_000); } catch (InterruptedException e) { return; } throw new Error(); });
        th.start(); Thread.sleep(20); th.interrupt(); th.join(2000);
        want("interrupt", !th.isAlive());
        want("parallel stream", IntStream.range(0, 1_000_000).parallel().filter(i -> i % 3 == 0).count() == 333_334);
    }

    static void garbage() {
        long bytes = 0;
        List<byte[]> kept = new ArrayList<>();
        for (int i = 0; i < 40_000; i++) {
            byte[] b = new byte[50_000];
            b[i % b.length] = 1;
            bytes += b.length;
            if (i % 100 == 0) kept.add(b);
            if (kept.size() > 200) kept.clear();
        }
        System.gc();
        long max = Runtime.getRuntime().maxMemory() >> 20;
        want("garbage collected: " + (bytes >> 20) + " MiB through " + max, bytes >> 20 > 1900);
    }

    static void files() throws Exception {
        Path d = Files.createTempDirectory("check"), f = d.resolve("été.txt");
        Files.writeString(f, "héllo\n".repeat(1000));
        want("files", Files.readString(f).length() == 6000 && Files.list(d).count() == 1);
        Files.copy(f, d.resolve("b"));
        Files.move(d.resolve("b"), d.resolve("c"), StandardCopyOption.ATOMIC_MOVE);
        want("attributes", Files.size(d.resolve("c")) == 7000 && Files.getLastModifiedTime(f).toMillis() > 0 && Files.getOwner(f).getName().equals(System.getProperty("user.name")));
        try (FileChannel c = FileChannel.open(f)) {
            var m = c.map(FileChannel.MapMode.READ_ONLY, 0, c.size());
            want("a mapped file", m.get(0) == 'h' && m.limit() == 7000);
        }
        for (Path p : List.of(f, d.resolve("c"), d)) Files.delete(p);
        Process p = new ProcessBuilder("sh", "-c", "read x; echo got $x; exit 3").redirectErrorStream(true).start();
        try (Writer w = p.outputWriter()) { w.write("this\n"); }
        String out = new String(p.getInputStream().readAllBytes()).trim();
        want("a process: " + out, p.waitFor() == 3 && out.equals("got this"));
    }

    static void network() throws Exception {
        try (ServerSocket s = new ServerSocket(0, 5, InetAddress.getLoopbackAddress())) {
            Thread t = new Thread(() -> {
                try (Socket c = s.accept()) { c.getOutputStream().write(c.getInputStream().readNBytes(5)); } catch (IOException e) { throw new UncheckedIOException(e); }
            });
            t.start();
            try (Socket c = new Socket(s.getInetAddress(), s.getLocalPort())) {
                c.getOutputStream().write("hello".getBytes());
                want("sockets", new String(c.getInputStream().readAllBytes()).equals("hello"));
            }
        }
        var web = com.sun.net.httpserver.HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        web.createContext("/", x -> { x.sendResponseHeaders(200, 3); x.getResponseBody().write("web".getBytes()); x.close(); });
        web.start();
        var r = HttpClient.newHttpClient().send(HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + web.getAddress().getPort() + "/")).build(), HttpResponse.BodyHandlers.ofString());
        web.stop(0);
        want("an HTTP client and server", r.body().equals("web"));
        want("interfaces", NetworkInterface.networkInterfaces().anyMatch(i -> { try { return i.isLoopback(); } catch (SocketException e) { return false; } }));
        javax.net.ssl.SSLContext.getDefault();
        byte[] h = java.security.MessageDigest.getInstance("SHA-256").digest("abc".getBytes());
        want("SHA-256, certificates", HexFormat.of().formatHex(h).startsWith("ba7816bf8f01cfea"));
    }

    static void window() throws Exception {
        var shown = new CountDownLatch(1);
        javax.swing.SwingUtilities.invokeAndWait(() -> {
            var f = new javax.swing.JFrame("Java on PrismOS");
            f.add(new javax.swing.JLabel("Java " + System.getProperty("java.version") + " - PrismOS - été") {
                @Override protected void paintComponent(java.awt.Graphics g) { super.paintComponent(g); shown.countDown(); }
            });
            f.setSize(500, 200);
            f.setVisible(true);
        });
        want("a window is painted", shown.await(20, TimeUnit.SECONDS));
        Thread.sleep(3000);
        System.exit(0);
    }

    public static void main(String[] args) throws Exception {
        if (args.length > 0) {
            if (args[0].equals("gc")) garbage(); else window();
            return;
        }
        for (String p : List.of("os.name", "os.version", "os.arch", "java.vm.name", "java.home", "user.name", "file.encoding", "native.encoding"))
            System.out.println("      " + p + " = " + System.getProperty(p));
        System.out.println("      processors = " + Runtime.getRuntime().availableProcessors());
        language(); compilers(); threads(); garbage(); files(); network();
    }
}
