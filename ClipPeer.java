import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.Proxy;
import java.net.URL;
import java.security.GeneralSecurityException;
import java.util.ArrayDeque;
import java.util.Iterator;

/**
 * One computer: a thread that waits for its clips and a thread that sends ours, with a
 * short queue so that a brief loss of connection does not lose clips.
 *
 * Plain Java without Android classes, so it can be tested against the real desktop daemon.
 */
final class ClipPeer {
    /** As in desktop/src/peer.rs. */
    private static final long MAX_AGE_MS = 5 * 60_000;
    private static final int MAX_QUEUED = 8;
    private static final int MAX_QUEUED_BYTES = 2 * ClipProto.MAX_BYTES;

    interface Host {
        boolean isPaused();

        /** False while the phone sleeps and need not listen for clips. */
        boolean isAwake();

        /** Fresh means copied minutes ago at most; after a sleep the latest clip may be hours old. */
        void onClip(ClipPeer peer, Item item, boolean fresh);

        void onSent(ClipPeer peer, Item item);

        /** Reachability changed. */
        void onStatus(ClipPeer peer);

        void log(String s);
    }

    static final class Item {
        final String type, mime, name, preview;
        final byte[] data;
        /** Marked as a password by the app that copied it. */
        final boolean secret;
        final long createdMs = nowMs();

        Item(String type, String mime, String name, byte[] data, String preview, boolean secret) {
            this.type = type;
            this.mime = mime;
            this.name = name;
            this.data = data;
            this.preview = preview;
            this.secret = secret;
        }
    }

    /** The computer runs with another token. */
    static final class WrongToken extends IOException {
        WrongToken() {
            super("wrong token");
        }
    }

    /** One run of the desktop daemon, and how its clock differs from ours. */
    private static final class Session {
        final String epoch;
        final long clockOffset;

        Session(String epoch, long clockOffset) {
            this.epoch = epoch;
            this.clockOffset = clockOffset;
        }
    }

    /** How the computers show this phone. */
    static volatile String deviceName = "";

    final String id;
    volatile String ip;
    volatile int port;
    volatile boolean reachable, wrongToken;
    volatile long lastSeenMs = -1;
    /** How long an unsent clip stays worth sending. */
    long itemTtlMs = 5 * 60_000;

    final ClipProto proto;
    private final Host host;
    private volatile boolean closed;
    private final ArrayDeque<Item> queue = new ArrayDeque<>();
    private final Object sessionLock = new Object();
    private Session session;
    private String lastEpoch;
    private long lastSeq;

    ClipPeer(String id, String ip, int port, ClipProto proto, Host host) {
        this.id = id;
        this.ip = ip;
        this.port = port;
        this.proto = proto;
        this.host = host;
    }

    static long nowMs() {
        return System.nanoTime() / 1_000_000;
    }

    void start() {
        startThread(this::pullLoop, "pull-" + id);
        startThread(this::pushLoop, "push-" + id);
    }

    private static void startThread(Runnable r, String name) {
        Thread t = new Thread(r, name);
        t.setDaemon(true);
        t.start();
    }

    void close() {
        closed = true;
        wake();
    }

    void moveTo(String newIp, int newPort) {
        ip = newIp;
        port = newPort;
        wake();
    }

    private void wake() {
        synchronized (queue) {
            queue.notifyAll();
        }
    }

    /** Sleeps, but wakes when the address changes or a clip is queued. */
    private void pause(long ms) {
        synchronized (queue) {
            try {
                if (!closed) queue.wait(ms);
            } catch (InterruptedException ignored) {}
        }
    }

    // MARK: - Requests

    private ClipProto.Frame exchange(String op, ClipProto.Frame f, int readTimeoutMs) throws IOException {
        HttpURLConnection conn = null;
        try {
            byte[] nonce = ClipProto.random(ClipProto.NONCE_LEN);
            byte[] body = proto.sealRequest(op, nonce, f);
            URL url = new URL("http", ip, port, "/v2/" + op);
            conn = (HttpURLConnection) url.openConnection(Proxy.NO_PROXY);
            conn.setConnectTimeout(4000);
            conn.setReadTimeout(readTimeoutMs);
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setFixedLengthStreamingMode(body.length);
            conn.setRequestProperty("Content-Type", "application/octet-stream");
            conn.setRequestProperty("X-CS-Nonce", ClipProto.hex(nonce));
            conn.setRequestProperty("X-CS-Auth", ClipProto.hex(proto.authMac(op, nonce, body.length)));
            try (OutputStream os = conn.getOutputStream()) {
                os.write(body);
            }
            int code = conn.getResponseCode();
            if (code == 403) throw new WrongToken();
            if (code != 200) throw new IOException("HTTP " + code);
            byte[] sealed;
            try (InputStream in = conn.getInputStream()) {
                sealed = readAtMost(in, ClipProto.MAX_FRAME);
            }
            if (sealed == null) throw new IOException("response too large");
            return proto.openResponse(op, nonce, sealed);
        } catch (GeneralSecurityException e) {
            throw new IOException("cannot verify the computer: " + e.getMessage());
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private Session session() throws IOException {
        synchronized (sessionLock) {
            if (session != null) return session;
            long sent = nowMs();
            ClipProto.Frame r = exchange("hello", new ClipProto.Frame().put("name", deviceName), 10_000);
            if (!id.equals(r.get("id", ""))) throw new IOException("another computer is at " + ip);
            String epoch = r.get("epoch", "");
            if (lastEpoch == null) {
                lastSeq = r.getLong("seq"); // what was copied before we met is not news
            } else if (!epoch.equals(lastEpoch)) {
                lastSeq = 0; // the daemon restarted and counts from the beginning
            }
            lastEpoch = epoch;
            session = new Session(epoch, r.getLong("now") - sent);
            return session;
        }
    }

    /** Sends a request, greeting the computer again if it no longer knows our session. */
    private ClipProto.Frame call(String op, ClipProto.Frame f, int readTimeoutMs) throws IOException {
        for (int attempt = 0; attempt < 2; attempt++) {
            Session s = session();
            // The greeting already proves the connection; a pull may take 25 s to answer.
            if (!reachable) seen();
            f.put("epoch", s.epoch).put("ts", Math.max(0, nowMs() + s.clockOffset));
            if (op.equals("pull")) {
                synchronized (sessionLock) {
                    f.put("since", lastSeq);
                }
            }
            ClipProto.Frame r = exchange(op, f, readTimeoutMs);
            if (!r.get("st", "").equals("stale")) return r;
            synchronized (sessionLock) {
                if (session == s) session = null;
            }
        }
        throw new IOException("the computer keeps rejecting our session");
    }

    private void seen() {
        lastSeenMs = nowMs();
        if (!reachable || wrongToken) {
            reachable = true;
            wrongToken = false;
            host.onStatus(this);
            wake();
        }
    }

    private void failed(String what, IOException e) {
        boolean bad = e instanceof WrongToken;
        synchronized (sessionLock) {
            session = null;
        }
        if (reachable || bad != wrongToken) {
            reachable = false;
            wrongToken = bad;
            host.log(what + " failed for " + id + " at " + ip + ": " + e.getMessage());
            host.onStatus(this);
        }
    }

    // MARK: - Computer -> phone

    private void pullLoop() {
        long backoff = 1000;
        while (!closed) {
            if (host.isPaused() || !host.isAwake()) {
                sleep(host.isPaused() ? 500 : 1500);
                continue;
            }
            try {
                ClipProto.Frame r = call("pull", new ClipProto.Frame(), 65_000);
                if (closed) return;
                seen();
                backoff = 1000;
                String st = r.get("st", "");
                if (st.equals("none")) continue;
                if (!st.equals("ok")) throw new IOException("status " + st);
                // Paused while waiting: leave the clip unread, so it comes after resume.
                if (host.isPaused()) continue;
                synchronized (sessionLock) {
                    lastSeq = r.getLong("seq");
                }
                host.onClip(this, new Item(r.get("type", "text"), r.get("mime", "text/plain"),
                        r.get("name", "clip.bin"), r.data, "", r.header.containsKey("secret")), isFresh(r));
            } catch (IOException e) {
                failed("Pull", e);
                pause(backoff);
                backoff = Math.min(backoff * 2, 10_000);
            } catch (RuntimeException e) {
                host.log("Pull error: " + e);
                sleep(2000);
            }
        }
    }

    /** 2.0 does not tell the age. */
    private static boolean isFresh(ClipProto.Frame r) {
        try {
            return r.getLong("age") <= MAX_AGE_MS;
        } catch (IOException e) {
            return false;
        }
    }

    private static void sleep(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {}
    }

    // MARK: - Phone -> computer

    void offer(Item item) {
        synchronized (queue) {
            // Only the newest text matters; every file and screenshot does.
            if (item.type.equals("text")) queue.removeIf(i -> i.type.equals("text"));
            queue.addLast(item);
            long bytes = 0;
            for (Item i : queue) bytes += i.data.length;
            while (queue.size() > MAX_QUEUED || bytes > MAX_QUEUED_BYTES) {
                bytes -= queue.removeFirst().data.length;
                host.log("Queue for " + id + " is full, dropped the oldest clip");
            }
            queue.notifyAll();
        }
    }

    private Item next() {
        synchronized (queue) {
            while (!closed) {
                for (Iterator<Item> it = queue.iterator(); it.hasNext(); ) {
                    Item i = it.next();
                    if (nowMs() - i.createdMs <= itemTtlMs) break;
                    it.remove();
                    host.log("Gave up sending " + i.type + " to " + id);
                }
                if (!queue.isEmpty() && !host.isPaused()) return queue.peekFirst();
                try {
                    queue.wait(queue.isEmpty() ? 0 : 500);
                } catch (InterruptedException ignored) {}
            }
            return null;
        }
    }

    private void pushLoop() {
        Item item;
        while ((item = next()) != null) {
            boolean done = true;
            try {
                ClipProto.Frame f = new ClipProto.Frame()
                        .put("type", item.type).put("mime", item.mime).put("name", item.name);
                if (item.secret) f.put("secret", 1);
                f.data = item.data;
                String st = call("clip", f, 60_000).get("st", "");
                seen();
                if (st.equals("ok") || st.equals("dup")) {
                    host.onSent(this, item);
                } else if (st.equals("busy")) {
                    done = false; // paused or overloaded
                    sleep(1000);
                } else {
                    host.log(id + " refused the clip: " + st);
                }
            } catch (IOException e) {
                failed("Push", e);
                done = false;
                pause(2000);
            } catch (RuntimeException e) {
                host.log("Push error: " + e);
            }
            if (done) {
                synchronized (queue) {
                    queue.remove(item);
                }
            }
        }
    }

    /** Returns null if there is more than the limit. */
    static byte[] readAtMost(InputStream in, int limit) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        int n;
        while ((n = in.read(buf)) > 0) {
            if (out.size() + n > limit) return null;
            out.write(buf, 0, n);
        }
        return out.toByteArray();
    }
}
