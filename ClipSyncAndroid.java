import android.content.AttributionSource;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ContentValues;
import android.content.IOnPrimaryClipChangedListener;
import android.net.Uri;
import android.os.Binder;
import android.os.Bundle;
import android.os.FileObserver;
import android.os.IBinder;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.Process;

import java.io.*;
import java.lang.reflect.Method;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

public class ClipSyncAndroid {
    private static final int HTTP_PORT = 45891;
    private static final int DISC_PORT = 45890;
    private static final int CTL_PORT = 45892;
    private static final int MAX_BYTES = 25 * 1024 * 1024; // 25 MB
    private static final String DEVICE_ID = "phone";
    private static final String CALLING_PKG = "com.android.shell";

    private static String TOKEN = "clipsync-local-secret";
    private static String STATE_DIR = "/data/local/tmp";
    private static String PEER_CACHE_FILE = "/data/local/tmp/clipsync_peer";
    private static String STATUS_FILE = "/data/local/tmp/clipsync_status.json";

    private static final AtomicReference<String> peerIp = new AtomicReference<>(null);
    private static volatile int peerPort = HTTP_PORT;
    private static volatile boolean paused = false;
    private static volatile boolean autoScreenshots = true;
    private static volatile boolean peerReachable = false;
    private static volatile long lastSeenMs = 0;
    private static final long startTimeMs = System.currentTimeMillis();
    private static FileObserver screenshotObserver;

    private static final AtomicLong txCount = new AtomicLong(0);
    private static final AtomicLong rxCount = new AtomicLong(0);
    private static final AtomicLong txBytes = new AtomicLong(0);
    private static final AtomicLong rxBytes = new AtomicLong(0);

    private static final ConcurrentHashMap<String, Long> recentFromPeer = new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Long> recentToPeer = new ConcurrentHashMap<>();
    private static final LinkedList<String> historyJson = new LinkedList<>();

    private static Object iClipboard;
    private static Method mGetPrimaryClip;
    private static Method mSetPrimaryClip;
    private static Method mAddListener;

    private static Object iActivityManager;
    private static Method mGetContentProviderExternal;
    private static Object iPowerManager;
    private static Method mIsInteractive;
    private static final IBinder providerToken = new Binder();
    private static AttributionSource attributionSource;
    private static final ConcurrentHashMap<String, Object> providerCache = new ConcurrentHashMap<>();

    private static final ExecutorService ioPool = Executors.newCachedThreadPool();

    public static void main(String[] args) throws Exception {
        for (int i = 0; i < args.length - 1; i++) {
            if ("--token".equals(args[i])) TOKEN = args[i + 1];
            else if ("--state-dir".equals(args[i])) STATE_DIR = args[i + 1];
        }
        File sd = new File(STATE_DIR);
        if (!sd.exists()) sd.mkdirs();
        PEER_CACHE_FILE = new File(sd, "peer.txt").getAbsolutePath();
        STATUS_FILE = new File(sd, "status.json").getAbsolutePath();

        log("ClipSync Android starting (UDP :" + DISC_PORT + ", CTL :" + CTL_PORT + ", state=" + STATE_DIR + ")");
        Looper.prepareMainLooper();

        initClipboardService();
        startLocalControlServer();
        startDiscoveryListener();
        startLongPollPuller();
        startStatusHeartbeat();
        startDailyCleanup();
        registerClipboardListener();
        startScreenshotWatcher();
        writeStatusJson();

        Looper.loop();
    }

    private static void log(String s) {
        System.err.println("[ClipSync] " + s);
        System.err.flush();
    }

    private static String jsonEsc(String s) {
        if (s == null) return "";
        StringBuilder sb = new StringBuilder(s.length() + 8);
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (c == '"') sb.append("\\\"");
            else if (c == '\\') sb.append("\\\\");
            else if (c == '\n') sb.append("\\n");
            else if (c == '\r') sb.append("\\r");
            else if (c == '\t') sb.append("\\t");
            else if (c < 0x20) sb.append(' ');
            else sb.append(c);
        }
        return sb.toString();
    }

    private static void recordHistory(String dir, String type, int size, String preview) {
        String clean = preview == null ? "" : preview.replaceAll("[\\r\\n]+", " ").trim();
        if (clean.length() > 80) clean = clean.substring(0, 80) + "...";
        String entry = "{\"dir\":\"" + dir + "\",\"type\":\"" + jsonEsc(type) +
                "\",\"size\":" + size + ",\"preview\":\"" + jsonEsc(clean) +
                "\",\"ts\":" + (System.currentTimeMillis() / 1000) + "}";
        synchronized (historyJson) {
            historyJson.addFirst(entry);
            while (historyJson.size() > 15) historyJson.removeLast();
        }
        writeStatusJson();
    }

    private static String buildStatusJson() {
        long now = System.currentTimeMillis();
        long uptime = (now - startTimeMs) / 1000;
        long lastAgo = lastSeenMs > 0 ? Math.max(0, (now - lastSeenMs) / 1000) : -1;
        String ip = peerIp.get();
        StringBuilder sb = new StringBuilder(1024);
        sb.append("{");
        sb.append("\"running\":true,");
        sb.append("\"pid\":").append(Process.myPid()).append(",");
        sb.append("\"uptimeSec\":").append(uptime).append(",");
        sb.append("\"paused\":").append(paused).append(",");
        sb.append("\"autoScreenshots\":").append(autoScreenshots).append(",");
        sb.append("\"peerIp\":").append(ip == null ? "null" : ("\"" + jsonEsc(ip) + "\"")).append(",");
        sb.append("\"peerPort\":").append(peerPort).append(",");
        sb.append("\"peerReachable\":").append(peerReachable).append(",");
        sb.append("\"lastSeenAgoSec\":").append(lastAgo).append(",");
        sb.append("\"txCount\":").append(txCount.get()).append(",");
        sb.append("\"rxCount\":").append(rxCount.get()).append(",");
        sb.append("\"txBytes\":").append(txBytes.get()).append(",");
        sb.append("\"rxBytes\":").append(rxBytes.get()).append(",");
        sb.append("\"binderFastIo\":").append(iActivityManager != null).append(",");
        sb.append("\"history\":[");
        synchronized (historyJson) {
            boolean first = true;
            for (String item : historyJson) {
                if (!first) sb.append(",");
                sb.append(item);
                first = false;
            }
        }
        sb.append("]}");
        return sb.toString();
    }

    private static synchronized void writeStatusJson() {
        try {
            File tmp = new File(STATUS_FILE + ".tmp");
            File dst = new File(STATUS_FILE);
            try (FileOutputStream fos = new FileOutputStream(tmp)) {
                fos.write(buildStatusJson().getBytes(StandardCharsets.UTF_8));
            }
            tmp.renameTo(dst);
        } catch (Exception ignored) {}
    }

    private static void startStatusHeartbeat() {
        ioPool.execute(() -> {
            while (true) {
                try {
                    Thread.sleep(5000);
                    writeStatusJson();
                } catch (InterruptedException ignored) {}
            }
        });
    }

    private static void startDailyCleanup() {
        ioPool.execute(() -> {
            try { Thread.sleep(15000); } catch (InterruptedException ignored) {}
            while (true) {
                try {
                    int removed = cleanupOldMedia(24 * 3600L);
                    if (removed > 0) {
                        log("Auto-cleanup removed " + removed + " file(s) older than 24h");
                    }
                } catch (Exception e) {
                    log("Auto-cleanup error: " + e);
                }
                try { Thread.sleep(6L * 3600 * 1000); } catch (InterruptedException ignored) {}
            }
        });
    }

    private static int cleanupOldMedia(long maxAgeSec) {
        int total = 0;
        long cutoffSec = (System.currentTimeMillis() / 1000L) - maxAgeSec;
        Object provider = getProvider("media");
        String[] collections = new String[] {
            "content://media/external/file",
            "content://media/external/downloads"
        };
        if (provider != null) {
            Method mDelete = findMethod(provider.getClass(), "delete", 3);
            if (mDelete != null) {
                for (String col : collections) {
                    try {
                        Bundle extras = new Bundle();
                        if (maxAgeSec > 0) {
                            extras.putString("android:query-arg-sql-selection",
                                    "(relative_path LIKE ? OR relative_path LIKE ?) AND date_modified < ?");
                            extras.putStringArray("android:query-arg-sql-selection-args",
                                    new String[]{"%.clipsync%", "%ClipSync%", String.valueOf(cutoffSec)});
                        } else {
                            extras.putString("android:query-arg-sql-selection",
                                    "relative_path LIKE ? OR relative_path LIKE ?");
                            extras.putStringArray("android:query-arg-sql-selection-args",
                                    new String[]{"%.clipsync%", "%ClipSync%"});
                        }
                        Object res = mDelete.invoke(provider, attributionSource, Uri.parse(col), extras);
                        if (res instanceof Integer) total += (Integer) res;
                    } catch (Exception e) {
                        log("MediaProvider delete failed on " + col + ": " + e);
                    }
                }
            }
        }
        // Sweep any leftover files on disk
        long cutoffMs = System.currentTimeMillis() - (maxAgeSec * 1000L);
        String[] dirs = new String[] {
            "/sdcard/.clipsync",
            "/sdcard/Download/ClipSync"
        };
        for (String d : dirs) {
            File dir = new File(d);
            File[] files = dir.listFiles();
            if (files == null) continue;
            for (File f : files) {
                if (f.isFile() && !".nomedia".equals(f.getName()) && (maxAgeSec <= 0 || f.lastModified() < cutoffMs)) {
                    if (f.delete()) total++;
                }
            }
        }
        return total;
    }

    private static void startLocalControlServer() {
        ioPool.execute(() -> {
            try (ServerSocket ss = new ServerSocket()) {
                ss.setReuseAddress(true);
                ss.bind(new InetSocketAddress("127.0.0.1", CTL_PORT));
                log("Local control API listening on 127.0.0.1:" + CTL_PORT);
                while (true) {
                    Socket s = ss.accept();
                    ioPool.execute(() -> handleControlClient(s));
                }
            } catch (Exception e) {
                log("Local control server error: " + e);
            }
        });
    }

    private static void handleControlClient(Socket s) {
        try (Socket sock = s) {
            sock.setSoTimeout(3000);
            BufferedReader br = new BufferedReader(new InputStreamReader(sock.getInputStream(), StandardCharsets.UTF_8));
            String line = br.readLine();
            if (line == null) return;
            String[] parts = line.split(" ");
            String path = parts.length >= 2 ? parts[1] : "/";
            while (true) {
                String h = br.readLine();
                if (h == null || h.isEmpty()) break;
            }

            if (path.startsWith("/pause")) {
                paused = true;
                log("Sync paused via control API");
                writeStatusJson();
            } else if (path.startsWith("/resume")) {
                paused = false;
                log("Sync resumed via control API");
                writeStatusJson();
            } else if (path.startsWith("/autoscreenshot/on")) {
                autoScreenshots = true;
                log("Auto-screenshots enabled");
                writeStatusJson();
            } else if (path.startsWith("/autoscreenshot/off")) {
                autoScreenshots = false;
                log("Auto-screenshots disabled");
                writeStatusJson();
            } else if (path.startsWith("/rediscover")) {
                peerIp.set(null);
                peerReachable = false;
                new File(PEER_CACHE_FILE).delete();
                log("Peer cache cleared; rediscovering...");
                writeStatusJson();
            } else if (path.startsWith("/cleanup")) {
                int removed = cleanupOldMedia(0);
                log("Manual cache cleanup removed " + removed + " item(s)");
                writeStatusJson();
            }

            byte[] body = buildStatusJson().getBytes(StandardCharsets.UTF_8);
            OutputStream os = sock.getOutputStream();
            String resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                    + body.length + "\r\nConnection: close\r\n\r\n";
            os.write(resp.getBytes(StandardCharsets.UTF_8));
            os.write(body);
            os.flush();
        } catch (Exception ignored) {}
    }

    private static void initClipboardService() throws Exception {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        IBinder binder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "clipboard");
        Class<?> stub = Class.forName("android.content.IClipboard$Stub");
        iClipboard = stub.getMethod("asInterface", IBinder.class).invoke(null, binder);

        Class<?> cls = iClipboard.getClass();
        mGetPrimaryClip = cls.getMethod("getPrimaryClip", String.class, String.class, int.class, int.class);
        mSetPrimaryClip = cls.getMethod("setPrimaryClip", ClipData.class, String.class, String.class, int.class, int.class);
        mAddListener = cls.getMethod("addPrimaryClipChangedListener",
                IOnPrimaryClipChangedListener.class, String.class, String.class, int.class, int.class);
        log("Connected to IClipboard (Android 17 5-arg API)");

        try {
            attributionSource = new AttributionSource.Builder(Process.myUid())
                    .setPackageName(CALLING_PKG)
                    .build();
            IBinder amBinder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "activity");
            Class<?> amStub = Class.forName("android.app.IActivityManager$Stub");
            iActivityManager = amStub.getMethod("asInterface", IBinder.class).invoke(null, amBinder);
            mGetContentProviderExternal = iActivityManager.getClass().getMethod(
                    "getContentProviderExternal", String.class, int.class, IBinder.class, String.class);
            log("Connected to IActivityManager for direct Binder ContentProvider I/O");
        } catch (Exception e) {
            log("Direct ContentProvider init skipped (will use CLI fallback): " + e);
        }

        try {
            IBinder pmBinder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "power");
            Class<?> pmStub = Class.forName("android.os.IPowerManager$Stub");
            iPowerManager = pmStub.getMethod("asInterface", IBinder.class).invoke(null, pmBinder);
            mIsInteractive = iPowerManager.getClass().getMethod("isInteractive");
            log("Connected to IPowerManager (sleep-aware sync enabled)");
        } catch (Exception e) {
            log("IPowerManager init skipped: " + e);
        }
    }

    private static boolean isScreenOn() {
        if (iPowerManager == null || mIsInteractive == null) return true;
        try {
            Object res = mIsInteractive.invoke(iPowerManager);
            return !(res instanceof Boolean) || (Boolean) res;
        } catch (Exception e) {
            return true;
        }
    }

    private static void markRecent(ConcurrentHashMap<String, Long> map, String hash) {
        long now = System.currentTimeMillis();
        map.put(hash, now);
        if (map.size() > 32) {
            map.entrySet().removeIf(e -> now - e.getValue() > 5000);
        }
    }

    private static boolean isRecent(ConcurrentHashMap<String, Long> map, String hash) {
        Long ts = map.get(hash);
        if (ts == null) return false;
        if (System.currentTimeMillis() - ts < 3500) return true;
        map.remove(hash);
        return false;
    }

    private static Object getProvider(String authority) {
        if (iActivityManager == null || mGetContentProviderExternal == null) return null;
        return providerCache.computeIfAbsent(authority, auth -> {
            try {
                Object holder = mGetContentProviderExternal.invoke(iActivityManager, auth, 0, providerToken, "*clipsync*");
                if (holder == null) return null;
                return holder.getClass().getField("provider").get(holder);
            } catch (Exception e) {
                log("getProvider(" + auth + ") failed: " + e);
                return null;
            }
        });
    }

    private static Method findMethod(Class<?> cls, String name, int argCount) {
        for (Method m : cls.getMethods()) {
            if (m.getName().equals(name) && m.getParameterCount() == argCount) return m;
        }
        return null;
    }

    private static void registerClipboardListener() throws Exception {
        IOnPrimaryClipChangedListener listener = new IOnPrimaryClipChangedListener.Stub() {
            @Override
            public void dispatchPrimaryClipChanged() {
                if (paused) return;
                ioPool.execute(ClipSyncAndroid::onLocalClipboardChanged);
            }
        };
        mAddListener.invoke(iClipboard, listener, CALLING_PKG, null, 0, 0);
        log("Registered IOnPrimaryClipChangedListener");
    }

    @SuppressWarnings("deprecation")
    private static void startScreenshotWatcher() {
        File dir = new File("/sdcard/Pictures/Screenshots");
        if (!dir.exists()) dir.mkdirs();
        screenshotObserver = new FileObserver(dir.getAbsolutePath(), FileObserver.CLOSE_WRITE | FileObserver.MOVED_TO) {
            @Override
            public void onEvent(int event, String path) {
                if (!autoScreenshots || paused || path == null || path.startsWith(".")) return;
                String lower = path.toLowerCase(Locale.ROOT);
                String mime;
                if (lower.endsWith(".png")) mime = "image/png";
                else if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) mime = "image/jpeg";
                else if (lower.endsWith(".webp")) mime = "image/webp";
                else return;

                File f = new File(dir, path);
                ioPool.execute(() -> {
                    try {
                        Thread.sleep(150);
                        if (!f.exists() || !f.isFile()) return;
                        long len = f.length();
                        if (len <= 0 || len > MAX_BYTES) return;
                        byte[] bytes = readAll(new FileInputStream(f));
                        if (bytes.length > 0 && bytes.length <= MAX_BYTES) {
                            log("Auto-screenshot detected: " + path + " (" + (bytes.length / 1024) + " KB)");
                            pushToPeer("image", mime, path, bytes, "Screenshot: " + path);
                        }
                    } catch (Exception e) {
                        log("Auto-screenshot read error: " + e);
                    }
                });
            }
        };
        screenshotObserver.startWatching();
        log("Watching /sdcard/Pictures/Screenshots (inotify, 0% CPU)");
    }

    private static void onLocalClipboardChanged() {
        if (paused) return;
        try {
            ClipData clip = (ClipData) mGetPrimaryClip.invoke(iClipboard, CALLING_PKG, null, 0, 0);
            if (clip == null || clip.getItemCount() == 0) return;

            ClipData.Item item = clip.getItemAt(0);
            ClipDescription desc = clip.getDescription();

            // 1. Check URI (image/screenshot/video/file)
            Uri uri = item.getUri();
            if (uri != null) {
                byte[] bytes = readUriBytes(uri);
                if (bytes != null && bytes.length > 0 && bytes.length <= MAX_BYTES) {
                    String mime = (desc != null && desc.getMimeTypeCount() > 0) ? desc.getMimeType(0) : "application/octet-stream";
                    String ctype = mime.startsWith("image/") ? "image" : "file";
                    String ext = extForMime(mime);
                    String name = "phone_" + (System.currentTimeMillis() / 1000) + "." + ext;
                    pushToPeer(ctype, mime, name, bytes, name);
                    return;
                }
            }

            // 2. Check Text
            CharSequence cs = item.getText();
            if (cs != null) {
                String text = cs.toString();
                if (!text.isEmpty()) {
                    byte[] data = text.getBytes(StandardCharsets.UTF_8);
                    if (data.length <= MAX_BYTES) {
                        pushToPeer("text", "text/plain", "clip.txt", data, text);
                    }
                }
            }
        } catch (Exception e) {
            log("onLocalClipboardChanged error: " + e);
        }
    }

    private static byte[] readUriBytes(Uri uri) {
        try {
            if ("file".equals(uri.getScheme())) {
                File f = new File(uri.getPath());
                if (f.exists() && f.length() <= MAX_BYTES) {
                    return readAll(new FileInputStream(f));
                }
            } else if ("content".equals(uri.getScheme())) {
                String auth = uri.getAuthority();
                if (auth != null) {
                    Object provider = getProvider(auth);
                    if (provider != null) {
                        try {
                            Method mOpen = findMethod(provider.getClass(), "openFile", 4);
                            if (mOpen != null) {
                                ParcelFileDescriptor pfd = (ParcelFileDescriptor) mOpen.invoke(
                                        provider, attributionSource, uri, "r", null);
                                if (pfd != null) {
                                    try (InputStream is = new ParcelFileDescriptor.AutoCloseInputStream(pfd)) {
                                        byte[] data = readAllLimited(is, MAX_BYTES);
                                        if (data != null && data.length > 0) return data;
                                    }
                                }
                            }
                        } catch (Exception e) {
                            providerCache.remove(auth);
                            log("Direct openFile(r) fallback for " + uri + ": " + e);
                        }
                    }
                }
                java.lang.Process p = new ProcessBuilder("content", "read", "--uri", uri.toString()).start();
                byte[] data = readAllLimited(p.getInputStream(), MAX_BYTES);
                p.waitFor();
                if (p.exitValue() == 0 && data != null && data.length > 0) {
                    return data;
                }
            }
        } catch (Exception e) {
            log("readUriBytes failed for " + uri + ": " + e);
        }
        return null;
    }

    private static void pushToPeer(String type, String mime, String name, byte[] data, String preview) {
        String hash = sha256Hex(data);
        if (isRecent(recentFromPeer, hash)) return;
        markRecent(recentToPeer, hash);
        String ip = peerIp.get();
        if (ip == null) return;

        HttpURLConnection conn = null;
        try {
            URL url = new URL("http://" + ip + ":" + peerPort + "/clip");
            conn = (HttpURLConnection) url.openConnection();
            conn.setConnectTimeout(4000);
            conn.setReadTimeout(60000);
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setFixedLengthStreamingMode(data.length);
            conn.setRequestProperty("X-Clip-Token", TOKEN);
            conn.setRequestProperty("X-Clip-Type", type);
            conn.setRequestProperty("X-Clip-Mime", mime);
            conn.setRequestProperty("X-Clip-Name", name);
            conn.setRequestProperty("X-Clip-Hash", hash);
            try (OutputStream os = conn.getOutputStream()) {
                os.write(data);
            }
            int code = conn.getResponseCode();
            if (code == 200) {
                peerReachable = true;
                lastSeenMs = System.currentTimeMillis();
                txCount.incrementAndGet();
                txBytes.addAndGet(data.length);
                recordHistory("tx", type, data.length, preview);
                log("Pushed " + type + " (" + data.length + " bytes) -> " + ip);
            }
        } catch (Exception e) {
            peerReachable = false;
            writeStatusJson();
            log("Push failed to " + ip + ": " + e.getMessage());
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private static void startDiscoveryListener() {
        try {
            File f = new File(PEER_CACHE_FILE);
            if (f.exists()) {
                String cached = new String(readAll(new FileInputStream(f)), StandardCharsets.UTF_8).trim();
                if (!cached.isEmpty()) {
                    peerIp.set(cached);
                    log("Loaded cached desktop peer: " + cached + ":" + peerPort);
                }
            }
        } catch (Exception ignored) {}

        ioPool.execute(() -> {
            try (DatagramSocket sock = new DatagramSocket(null)) {
                sock.setReuseAddress(true);
                sock.setBroadcast(true);
                sock.setSoTimeout(3000);
                sock.bind(new InetSocketAddress(DISC_PORT));
                byte[] buf = new byte[1024];
                byte[] probe = ("{\"discover\":true,\"token\":\"" + TOKEN + "\"}").getBytes(StandardCharsets.UTF_8);
                long lastProbe = 0;
                while (true) {
                    long now = System.currentTimeMillis();
                    if ((peerIp.get() == null || !peerReachable) && now - lastProbe > 4000) {
                        lastProbe = now;
                        try {
                            sock.send(new DatagramPacket(probe, probe.length, InetAddress.getByName("255.255.255.255"), DISC_PORT));
                        } catch (Exception ignored) {}
                    }
                    try {
                        DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                        sock.receive(pkt);
                        String s = new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8);
                        if (s.contains("\"token\":\"" + TOKEN + "\"") && !s.contains("\"id\":\"" + DEVICE_ID + "\"") && !s.contains("\"discover\":true")) {
                            String ip = pkt.getAddress().getHostAddress();
                            String prev = peerIp.getAndSet(ip);
                            if (!ip.equals(prev)) {
                                log("Discovered desktop peer: " + ip + ":" + peerPort);
                                try (FileOutputStream fos = new FileOutputStream(PEER_CACHE_FILE)) {
                                    fos.write(ip.getBytes(StandardCharsets.UTF_8));
                                } catch (Exception ignored) {}
                                writeStatusJson();
                            }
                        }
                    } catch (SocketTimeoutException ignored) {}
                }
            } catch (Exception e) {
                log("UDP listener error: " + e);
            }
        });
    }

    private static void startLongPollPuller() {
        ioPool.execute(() -> {
            long lastPulledSeq = 0;
            boolean needsInitSync = true;
            long screenOffSince = 0;
            while (true) {
                if (paused) {
                    try { Thread.sleep(500); } catch (InterruptedException ignored) {}
                    continue;
                }
                // Sleep-aware mode: if screen is off > 15s, pause polling until phone wakes up
                // Upon wake-up, next /pull fetches ONLY the single latest clip from Mac
                if (!isScreenOn()) {
                    long now = System.currentTimeMillis();
                    if (screenOffSince == 0) screenOffSince = now;
                    if (now - screenOffSince > 15000) {
                        try { Thread.sleep(1500); } catch (InterruptedException ignored) {}
                        continue;
                    }
                } else {
                    screenOffSince = 0;
                }
                String ip = peerIp.get();
                if (ip == null) {
                    peerReachable = false;
                    try { Thread.sleep(1000); } catch (InterruptedException ignored) {}
                    continue;
                }
                HttpURLConnection conn = null;
                try {
                    URL url = new URL("http://" + ip + ":" + peerPort + "/pull");
                    conn = (HttpURLConnection) url.openConnection();
                    conn.setConnectTimeout(4000);
                    conn.setReadTimeout(65000);
                    conn.setRequestMethod("GET");
                    conn.setRequestProperty("X-Clip-Token", TOKEN);
                    if (needsInitSync) {
                        conn.setRequestProperty("X-Clip-Init", "1");
                    } else {
                        conn.setRequestProperty("X-Clip-Since-Seq", String.valueOf(lastPulledSeq));
                    }

                    int code = conn.getResponseCode();
                    if (code == 204) {
                        if (needsInitSync) {
                            String seqHdr = conn.getHeaderField("X-Clip-Seq");
                            if (seqHdr != null) {
                                try { lastPulledSeq = Long.parseLong(seqHdr.trim()); } catch (NumberFormatException ignored) {}
                            }
                            needsInitSync = false;
                            log("Initial seq synced at #" + lastPulledSeq + " (skipped stale clipboard)");
                        }
                        boolean changed = !peerReachable;
                        peerReachable = true;
                        lastSeenMs = System.currentTimeMillis();
                        if (changed) writeStatusJson();
                        continue;
                    }
                    if (code != 200) {
                        peerReachable = false;
                        writeStatusJson();
                        Thread.sleep(2000);
                        continue;
                    }

                    peerReachable = true;
                    lastSeenMs = System.currentTimeMillis();

                    String seqHdr = conn.getHeaderField("X-Clip-Seq");
                    if (seqHdr != null) {
                        try { lastPulledSeq = Long.parseLong(seqHdr.trim()); } catch (NumberFormatException ignored) {}
                    }
                    String ctype = conn.getHeaderField("X-Clip-Type");
                    if (ctype == null) ctype = "text";
                    String mime = conn.getHeaderField("X-Clip-Mime");
                    if (mime == null) mime = "text/plain";
                    String rawName = conn.getHeaderField("X-Clip-Name");
                    if (rawName == null) rawName = "clip.bin";
                    String safeName = new File(rawName).getName().replaceAll("[^a-zA-Z0-9._ -]", "_").trim();
                    if (safeName.isEmpty()) safeName = "clip.bin";

                    int contentLen = conn.getContentLength();
                    byte[] body = readAllLimited(conn.getInputStream(), MAX_BYTES, contentLen);
                    if (body == null || body.length == 0) continue;

                    String hash = sha256Hex(body);
                    // Suppress only immediate echo of what phone itself just sent to Mac
                    if (isRecent(recentToPeer, hash)) continue;
                    markRecent(recentFromPeer, hash);

                    applyIncomingClip(ctype, mime, safeName, body, ip);
                } catch (Exception e) {
                    if (peerReachable) {
                        peerReachable = false;
                        writeStatusJson();
                    }
                    try { Thread.sleep(2000); } catch (InterruptedException ignored) {}
                } finally {
                    if (conn != null) conn.disconnect();
                }
            }
        });
    }

    private static void applyIncomingClip(String ctype, String mime, String safeName, byte[] body, String remoteIP) {
        try {
            if ("text".equals(ctype)) {
                String text = new String(body, StandardCharsets.UTF_8);
                ClipData cd = ClipData.newPlainText("ClipSync", text);
                mSetPrimaryClip.invoke(iClipboard, cd, CALLING_PKG, null, 0, 0);
                rxCount.incrementAndGet();
                rxBytes.addAndGet(body.length);
                recordHistory("rx", "text", body.length, text);
                log("Received text (" + text.length() + " chars) from " + remoteIP);
            } else {
                boolean isImage = "image".equals(ctype) || mime.startsWith("image/");
                boolean isVideo = mime.startsWith("video/");
                Uri contentUri = writeMediaStore(safeName, mime, isImage, isVideo, body);
                rxCount.incrementAndGet();
                rxBytes.addAndGet(body.length);
                recordHistory("rx", isImage ? "image" : "file", body.length, safeName);
                if (contentUri != null) {
                    ClipDescription cdDesc = new ClipDescription("ClipSync", new String[]{mime});
                    ClipData cd = new ClipData(cdDesc, new ClipData.Item(contentUri));
                    mSetPrimaryClip.invoke(iClipboard, cd, CALLING_PKG, null, 0, 0);
                    log("Received " + ctype + " '" + safeName + "' (" + (body.length / 1024) + " KB) -> " + contentUri);
                } else {
                    File dir = new File("/sdcard/.clipsync");
                    if (!dir.exists()) dir.mkdirs();
                    File dst = new File(dir, safeName);
                    try (FileOutputStream fos = new FileOutputStream(dst)) {
                        fos.write(body);
                    }
                    log("Fallback saved " + dst.getAbsolutePath() + " (" + (body.length / 1024) + " KB)");
                }
            }
        } catch (Exception e) {
            log("applyIncomingClip error: " + e);
        }
    }

    private static Uri writeMediaStore(String displayName, String mime, boolean isImage, boolean isVideo, byte[] body) {
        // Store everything in /sdcard/.clipsync via external/file so Gallery & Downloads stay clean
        String collection = "content://media/external/file";
        String relPath = ".clipsync";
        try {
            File dir = new File("/sdcard/.clipsync");
            if (!dir.exists()) dir.mkdirs();
        } catch (Exception ignored) {}

        // Fast path: direct Binder IPC to MediaProvider (~10ms instead of ~3000ms CLI)
        Object provider = getProvider("media");
        if (provider != null) {
            try {
                Method mInsert = findMethod(provider.getClass(), "insert", 4);
                Method mOpen = findMethod(provider.getClass(), "openFile", 4);
                Method mDelete = findMethod(provider.getClass(), "delete", 3);
                if (mInsert != null && mOpen != null) {
                    // Replace existing file with the same name in .clipsync instead of creating "name (1)", "name (2)"
                    if (mDelete != null) {
                        try {
                            Bundle delArgs = new Bundle();
                            delArgs.putString("android:query-arg-sql-selection",
                                    "relative_path=? AND _display_name=?");
                            delArgs.putStringArray("android:query-arg-sql-selection-args",
                                    new String[]{".clipsync/", displayName});
                            mDelete.invoke(provider, attributionSource, Uri.parse(collection), delArgs);
                        } catch (Exception ignored) {}
                    }
                    try {
                        File old = new File("/sdcard/.clipsync", displayName);
                        if (old.exists()) old.delete();
                    } catch (Exception ignored) {}

                    ContentValues cv = new ContentValues();
                    cv.put("_display_name", displayName);
                    cv.put("mime_type", mime);
                    cv.put("relative_path", relPath);
                    Uri inserted = (Uri) mInsert.invoke(provider, attributionSource, Uri.parse(collection), cv, Bundle.EMPTY);
                    if (inserted != null) {
                        ParcelFileDescriptor pfd = (ParcelFileDescriptor) mOpen.invoke(provider, attributionSource, inserted, "w", null);
                        if (pfd != null) {
                            try (OutputStream os = new ParcelFileDescriptor.AutoCloseOutputStream(pfd)) {
                                os.write(body);
                                os.flush();
                            }
                            return inserted;
                        }
                    }
                }
            } catch (Exception e) {
                providerCache.remove("media");
                log("Direct MediaProvider write failed (falling back to CLI): " + e);
            }
        }

        // Fallback: content CLI
        try {
            java.lang.Process ins = new ProcessBuilder(
                    "content", "insert",
                    "--uri", collection,
                    "--bind", "_display_name:s:" + displayName,
                    "--bind", "mime_type:s:" + mime,
                    "--bind", "relative_path:s:" + relPath
            ).redirectErrorStream(true).start();
            String insOut = new String(readAll(ins.getInputStream()), StandardCharsets.UTF_8).trim();
            ins.waitFor();
            if (ins.exitValue() != 0) {
                log("MediaStore insert failed: " + insOut);
                return null;
            }

            java.lang.Process qry = new ProcessBuilder(
                    "content", "query",
                    "--uri", collection,
                    "--projection", "_id",
                    "--where", "_display_name='" + displayName + "'"
            ).redirectErrorStream(true).start();
            String qryOut = new String(readAll(qry.getInputStream()), StandardCharsets.UTF_8).trim();
            qry.waitFor();

            String id = null;
            int idx = qryOut.lastIndexOf("_id=");
            if (idx >= 0) {
                String tail = qryOut.substring(idx + 4).trim();
                StringBuilder sb = new StringBuilder();
                for (int i = 0; i < tail.length(); i++) {
                    char c = tail.charAt(i);
                    if (Character.isDigit(c)) sb.append(c);
                    else break;
                }
                if (sb.length() > 0) id = sb.toString();
            }
            if (id == null) {
                log("MediaStore query found no _id for " + displayName + ": " + qryOut);
                return null;
            }

            String uriStr = collection + "/" + id;
            java.lang.Process wr = new ProcessBuilder("content", "write", "--uri", uriStr).redirectErrorStream(true).start();
            try (OutputStream os = wr.getOutputStream()) {
                os.write(body);
            }
            String wrOut = new String(readAll(wr.getInputStream()), StandardCharsets.UTF_8).trim();
            wr.waitFor();
            if (wr.exitValue() != 0) {
                log("MediaStore write failed for " + uriStr + ": " + wrOut);
                return null;
            }
            return Uri.parse(uriStr);
        } catch (Exception e) {
            log("writeMediaStore error: " + e);
            return null;
        }
    }

    private static String extForMime(String mime) {
        if (mime == null) return "bin";
        if (mime.contains("png")) return "png";
        if (mime.contains("jpeg") || mime.contains("jpg")) return "jpg";
        if (mime.contains("webp")) return "webp";
        if (mime.contains("gif")) return "gif";
        if (mime.contains("mp4")) return "mp4";
        if (mime.contains("pdf")) return "pdf";
        return "bin";
    }

    private static byte[] readAll(InputStream in) throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        int n;
        while ((n = in.read(buf)) > 0) baos.write(buf, 0, n);
        return baos.toByteArray();
    }

    private static byte[] readAllLimited(InputStream in, int limit) throws IOException {
        return readAllLimited(in, limit, -1);
    }

    private static byte[] readAllLimited(InputStream in, int limit, int expectedLen) throws IOException {
        if (expectedLen > limit) return null;
        if (expectedLen > 0) {
            byte[] exact = new byte[expectedLen];
            int off = 0;
            while (off < expectedLen) {
                int n = in.read(exact, off, expectedLen - off);
                if (n < 0) break;
                off += n;
            }
            return off == expectedLen ? exact : Arrays.copyOf(exact, off);
        }
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        int total = 0, n;
        while ((n = in.read(buf)) > 0) {
            total += n;
            if (total > limit) return null;
            baos.write(buf, 0, n);
        }
        return baos.toByteArray();
    }

    private static String sha256Hex(byte[] data) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] dig = md.digest(data);
            StringBuilder sb = new StringBuilder(dig.length * 2);
            for (byte b : dig) sb.append(String.format("%02x", b));
            return sb.toString();
        } catch (Exception e) {
            return String.valueOf(Arrays.hashCode(data));
        }
    }
}
