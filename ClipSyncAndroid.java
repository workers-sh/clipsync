import android.content.AttributionSource;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ContentValues;
import android.content.IOnPrimaryClipChangedListener;
import android.net.Uri;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.FileObserver;
import android.os.IBinder;
import android.os.Looper;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.PersistableBundle;
import android.os.Process;

import java.io.*;
import java.lang.reflect.Method;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicLong;

public class ClipSyncAndroid {
    private static final int DISC_PORT = 45890;
    private static final int CTL_PORT = 45892;
    private static final int MAX_BYTES = ClipProto.MAX_BYTES;
    private static final int MAX_LOG_BYTES = 512 * 1024;
    private static final int MAX_PEERS = 8;
    private static final int MAX_PAIRINGS = 8;
    private static final int MAX_HISTORY = 100;
    private static final String APP_LINK = "sh.workers.clipsync.link";
    private static final String HIDDEN = "••••••••";
    private static final String SENSITIVE = "android.content.extra.IS_SENSITIVE";
    private static final String CALLING_PKG = "com.android.shell";

    private static final Object LOG_LOCK = new Object();
    private static File stateDir = new File("/data/local/tmp/clipsync");
    /** One per token, by tag: computers with the same token belong together. */
    private static final Map<String, Pairing> pairings = new ConcurrentSkipListMap<>();
    /** The quick panel app, as checked by ctl.sh; -1 if it is not installed. */
    private static int appUid = -1;
    private static final Semaphore appCall = new Semaphore(1);
    private static String ctlKey;

    private static final class Pairing {
        final String token;
        final ClipProto proto;

        Pairing(String token) throws GeneralSecurityException {
            this.token = token;
            proto = new ClipProto(token);
        }
    }

    /** By pairing and id. */
    private static final ConcurrentHashMap<String, ClipPeer> peers = new ConcurrentHashMap<>();
    /** Address of a computer that runs with another token, and when we last heard it. */
    private static volatile String strangerIp;
    private static volatile long strangerSeenMs;
    private static volatile boolean paused = false;
    private static volatile boolean autoScreenshots = true;
    private static volatile boolean skipSensitive = false;
    private static final long startTimeMs = System.currentTimeMillis();
    private static FileObserver screenshotObserver;

    private static final AtomicLong txCount = new AtomicLong(0);
    private static final AtomicLong rxCount = new AtomicLong(0);
    private static final AtomicLong txBytes = new AtomicLong(0);
    private static final AtomicLong rxBytes = new AtomicLong(0);

    private static final ConcurrentHashMap<String, Long> recentFromPeer = new ConcurrentHashMap<>();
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
    /** An AttributionSource; that class exists only since Android 12. */
    private static Object attributionSource;
    private static final ConcurrentHashMap<String, Object> providerCache = new ConcurrentHashMap<>();

    private static final ExecutorService ioPool = Executors.newCachedThreadPool();

    public static void main(String[] args) throws Exception {
        for (int i = 0; i < args.length - 1; i++) {
            if ("--state-dir".equals(args[i])) stateDir = new File(args[i + 1]);
            if ("--app-uid".equals(args[i])) appUid = Integer.parseInt(args[i + 1]);
        }
        stateDir.mkdirs();
        ClipPeer.deviceName = Build.MODEL.replaceAll("[\\r\\n]", " ");
        for (String token : readFile("tokens").split("\n")) {
            if (ClipProto.isToken(token)) addPairing(token);
        }
        loadHistory();
        ctlKey = ClipProto.hex(ClipProto.random(16));
        loadSettings();

        log("ClipSync Android starting (UDP :" + DISC_PORT + ", CTL :" + CTL_PORT + ")");
        Looper.prepareMainLooper();

        initClipboardService();
        startLocalControlServer();
        loadPeers();
        startDiscovery();
        startDailyCleanup();
        registerClipboardListener();
        startScreenshotWatcher();

        Looper.loop();
    }

    private static void log(String s) {
        // Callers may hold other locks, so this one must stay innermost.
        synchronized (LOG_LOCK) {
            // The log is opened for appending, so it can be emptied while in use.
            File f = new File(stateDir, "clipsync.log");
            if (f.length() > MAX_LOG_BYTES) {
                try {
                    new FileOutputStream(f).close();
                } catch (IOException ignored) {}
            }
            System.err.println("[ClipSync] " + s);
            System.err.flush();
        }
    }

    private static String readFile(String name) {
        try (InputStream in = new FileInputStream(new File(stateDir, name))) {
            byte[] data = ClipPeer.readAtMost(in, 64 * 1024);
            return data == null ? "" : new String(data, StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    /** Replaces a file in one step, so readers never see half of it. */
    private static synchronized void writeFile(String name, String text) {
        File tmp = new File(stateDir, name + ".tmp");
        tmp.delete();
        try {
            tmp.createNewFile();
            tmp.setReadable(false, false);
            tmp.setReadable(true, true);
            try (FileOutputStream out = new FileOutputStream(tmp)) {
                out.write(text.getBytes(StandardCharsets.UTF_8));
            }
            if (!tmp.renameTo(new File(stateDir, name))) throw new IOException("rename failed");
        } catch (IOException e) {
            log("Cannot write " + name + ": " + e);
        }
    }

    private static void loadSettings() {
        String s = readFile("settings");
        autoScreenshots = !s.contains("autoScreenshots=false");
        skipSensitive = s.contains("skipSensitive=true");
    }

    private static void saveSettings() {
        writeFile("settings", "autoScreenshots=" + autoScreenshots + "\nskipSensitive=" + skipSensitive + "\n");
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

    private static void loadHistory() {
        for (String line : readFile("history").split("\n")) {
            if (line.startsWith("{") && line.endsWith("}")) historyJson.add(line);
        }
    }

    private static void recordHistory(String dir, String type, int size, String preview) {
        String clean = preview == null ? "" : preview.replaceAll("[\\r\\n]+", " ").trim();
        if (clean.length() > 80) clean = clean.substring(0, 80) + "...";
        // One line per entry; jsonEsc leaves no line breaks.
        String entry = "{\"dir\":\"" + dir + "\",\"type\":\"" + jsonEsc(type) +
                "\",\"size\":" + size + ",\"preview\":\"" + jsonEsc(clean) +
                "\",\"ts\":" + (System.currentTimeMillis() / 1000) + "}";
        synchronized (historyJson) {
            historyJson.addFirst(entry);
            while (historyJson.size() > MAX_HISTORY) historyJson.removeLast();
            writeFile("history", String.join("\n", historyJson));
        }
    }

    private static String buildStatusJson() {
        long now = System.currentTimeMillis();
        long uptime = (now - startTimeMs) / 1000;
        StringBuilder sb = new StringBuilder(1024);
        sb.append("{");
        sb.append("\"running\":true,");
        sb.append("\"pid\":").append(Process.myPid()).append(",");
        sb.append("\"uptimeSec\":").append(uptime).append(",");
        sb.append("\"paused\":").append(paused).append(",");
        sb.append("\"autoScreenshots\":").append(autoScreenshots).append(",");
        sb.append("\"skipSensitive\":").append(skipSensitive).append(",");
        String stranger = ClipPeer.nowMs() - strangerSeenMs < 15_000 ? strangerIp : null;
        sb.append("\"strangerIp\":").append(stranger == null ? "null" : "\"" + jsonEsc(stranger) + "\"").append(",");
        sb.append("\"pairings\":[");
        String sep = "";
        for (String tag : pairings.keySet()) {
            sb.append(sep).append('"').append(tag).append('"');
            sep = ",";
        }
        sb.append("],");
        sb.append("\"peers\":[");
        sep = "";
        for (ClipPeer p : peers.values()) {
            long ago = p.lastSeenMs < 0 ? -1 : (ClipPeer.nowMs() - p.lastSeenMs) / 1000;
            sb.append(sep).append("{\"id\":\"").append(jsonEsc(p.id))
                    .append("\",\"pairing\":\"").append(p.proto.tag)
                    .append("\",\"ip\":\"").append(jsonEsc(p.ip))
                    .append("\",\"port\":").append(p.port)
                    .append(",\"reachable\":").append(p.reachable)
                    .append(",\"wrongToken\":").append(p.wrongToken)
                    .append(",\"lastSeenAgoSec\":").append(ago).append("}");
            sep = ",";
        }
        sb.append("],");
        sb.append("\"txCount\":").append(txCount.get()).append(",");
        sb.append("\"rxCount\":").append(rxCount.get()).append(",");
        sb.append("\"txBytes\":").append(txBytes.get()).append(",");
        sb.append("\"rxBytes\":").append(rxBytes.get()).append(",");
        sb.append("\"binderFastIo\":").append(attributionSource != null).append(",");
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
                                    "(relative_path=? OR relative_path=?) AND date_modified < ?");
                            extras.putStringArray("android:query-arg-sql-selection-args",
                                    new String[]{".clipsync/", "Download/ClipSync/", String.valueOf(cutoffSec)});
                        } else {
                            extras.putString("android:query-arg-sql-selection",
                                    "relative_path=? OR relative_path=?");
                            extras.putStringArray("android:query-arg-sql-selection-args",
                                    new String[]{".clipsync/", "Download/ClipSync/"});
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
        Semaphore slots = new Semaphore(8);
        forever("Control server", () -> {
            try (ServerSocket ss = new ServerSocket()) {
                ss.setReuseAddress(true);
                ss.bind(new InetSocketAddress("127.0.0.1", CTL_PORT));
                writeFile("ctl.key", ctlKey);
                log("Local control API listening on 127.0.0.1:" + CTL_PORT);
                while (true) {
                    Socket s = ss.accept();
                    if (!slots.tryAcquire()) {
                        s.close();
                        continue;
                    }
                    ioPool.execute(() -> {
                        try {
                            handleControlClient(s);
                        } finally {
                            slots.release();
                        }
                    });
                }
            }
        });
    }

    private interface Body {
        void run() throws Exception;
    }

    /** Restarts a service loop when it fails, for example because the port is still taken. */
    private static void forever(String name, Body body) {
        ioPool.execute(() -> {
            while (true) {
                try {
                    body.run();
                } catch (Exception e) {
                    log(name + " error: " + e);
                }
                try { Thread.sleep(3000); } catch (InterruptedException ignored) {}
            }
        });
    }

    /** Any app on the phone, and any web page, can reach this port: only the key holder may use it. */
    private static boolean isAuthorized(String[] head) {
        if (!head[0].startsWith("POST ")) return false;
        for (String line : head) {
            if (line.startsWith("X-Clip-Ctl: ")) {
                return MessageDigest.isEqual(ClipProto.utf8(line.substring(12).trim()), ClipProto.utf8(ctlKey));
            }
        }
        return false;
    }

    private static void handleControlClient(Socket s) {
        try (Socket sock = s) {
            sock.setSoTimeout(3000);
            InputStream in = sock.getInputStream();
            StringBuilder sb = new StringBuilder();
            while (sb.indexOf("\r\n\r\n") < 0) {
                int c = in.read();
                if (c < 0 || sb.length() > 2048) return;
                sb.append((char) c);
            }
            String[] head = sb.toString().split("\r\n");
            OutputStream os = sock.getOutputStream();
            if (head[0].startsWith("POST /app ")) {
                // Our app cannot find us by itself. Anyone may ask, but only the app gets the link.
                os.write(ClipProto.utf8("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"));
                callApp();
                return;
            }
            if (!isAuthorized(head)) {
                os.write(ClipProto.utf8("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
                return;
            }
            byte[] body = ClipProto.utf8(control(head[0].split(" ")[1]));
            os.write(ClipProto.utf8("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                    + body.length + "\r\nConnection: close\r\n\r\n"));
            os.write(body);
            os.flush();
        } catch (Exception ignored) {}
    }

    /** Carries out a command from the WebUI or the app and returns the status after it. */
    private static String control(String path) {
        String error = null;
        String arg = path.substring(path.lastIndexOf('/') + 1);
        if (path.startsWith("/pair/")) {
            error = pair(arg);
            log("Control: /pair" + (error == null ? "" : ": " + error));
        } else if (path.startsWith("/unpair/")) {
            unpair(arg);
        } else {
            switch (path) {
                case "/pause": paused = true; break;
                case "/resume": paused = false; break;
                case "/autoscreenshot/on": autoScreenshots = true; saveSettings(); break;
                case "/autoscreenshot/off": autoScreenshots = false; saveSettings(); break;
                case "/skipsensitive/on": skipSensitive = true; saveSettings(); break;
                case "/skipsensitive/off": skipSensitive = false; saveSettings(); break;
                case "/rediscover": forgetPeers(); break;
                case "/cleanup": log("Manual cleanup removed " + cleanupOldMedia(0) + " item(s)"); break;
                case "/clear-history":
                    synchronized (historyJson) {
                        historyJson.clear();
                        writeFile("history", "");
                    }
                    break;
                default: break;
            }
            if (!path.equals("/status")) log("Control: " + path);
        }
        String status = buildStatusJson();
        return error == null ? status : "{\"error\":\"" + error + "\"," + status.substring(1);
    }

    // MARK: - The quick panel app

    /** What the app holds on to. Binder tells who is calling, so no key is needed. */
    private static final Binder APP_BINDER = new Binder() {
        @Override
        protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                throws android.os.RemoteException {
            if (code != FIRST_CALL_TRANSACTION) return super.onTransact(code, data, reply, flags);
            if (getCallingUid() != appUid) throw new SecurityException("not our app");
            data.enforceInterface(APP_LINK);
            String path = data.readString();
            long id = clearCallingIdentity();
            String answer;
            try {
                answer = control(path == null ? "/status" : path);
            } finally {
                restoreCallingIdentity(id);
            }
            reply.writeNoException();
            reply.writeString(answer);
            return true;
        }
    };

    private static void callApp() {
        if (appUid < 0 || iActivityManager == null || !appCall.tryAcquire()) return;
        ioPool.execute(() -> {
            try {
                Object holder = mGetContentProviderExternal.invoke(iActivityManager, APP_LINK, 0, providerToken, "*clipsync*");
                if (holder == null) throw new IllegalStateException("the app has no link");
                try {
                    Bundle extras = new Bundle();
                    extras.putBinder("binder", APP_BINDER);
                    callProvider(holder.getClass().getField("provider").get(holder), "link", extras);
                } finally {
                    // Otherwise the system would keep the app running.
                    iActivityManager.getClass()
                            .getMethod("removeContentProviderExternalAsUser", String.class, IBinder.class, int.class)
                            .invoke(iActivityManager, APP_LINK, providerToken, 0);
                }
            } catch (Exception e) {
                Throwable cause = e.getCause() == null ? e : e.getCause();
                log("Cannot reach the app: " + cause);
            } finally {
                appCall.release();
            }
        });
    }

    /**
     * IContentProvider.call takes the package in Android 10, a tag as well in 11 and an
     * AttributionSource since 12. Short overloads without the authority do not work.
     */
    private static void callProvider(Object provider, String method, Bundle extras) throws ReflectiveOperationException {
        Method call = null;
        for (Method m : provider.getClass().getMethods()) {
            if (!m.getName().equals("call") || m.getParameterCount() < 5) continue;
            if (call == null || m.getParameterTypes()[0] != String.class) call = m;
        }
        if (call == null) throw new NoSuchMethodException("IContentProvider.call");
        if (call.getParameterTypes()[0] != String.class) {
            call.invoke(provider, attributionSource, APP_LINK, method, null, extras);
        } else if (call.getParameterCount() == 6) {
            call.invoke(provider, CALLING_PKG, null, APP_LINK, method, null, extras);
        } else {
            call.invoke(provider, CALLING_PKG, APP_LINK, method, null, extras);
        }
    }

    private static void initClipboardService() throws Exception {
        Class<?> sm = Class.forName("android.os.ServiceManager");
        IBinder binder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "clipboard");
        Class<?> stub = Class.forName("android.content.IClipboard$Stub");
        iClipboard = stub.getMethod("asInterface", IBinder.class).invoke(null, binder);

        mGetPrimaryClip = clipboardMethod("getPrimaryClip");
        mSetPrimaryClip = clipboardMethod("setPrimaryClip");
        mAddListener = clipboardMethod("addPrimaryClipChangedListener");
        log("Connected to IClipboard (" + mGetPrimaryClip.getParameterCount() + "-argument API)");

        try {
            if (Build.VERSION.SDK_INT >= 31) {
                attributionSource = new AttributionSource.Builder(Process.myUid())
                        .setPackageName(CALLING_PKG)
                        .build();
            }
            IBinder amBinder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "activity");
            Class<?> amStub = Class.forName("android.app.IActivityManager$Stub");
            iActivityManager = amStub.getMethod("asInterface", IBinder.class).invoke(null, amBinder);
            mGetContentProviderExternal = iActivityManager.getClass().getMethod(
                    "getContentProviderExternal", String.class, int.class, IBinder.class, String.class);
            log("Connected to IActivityManager for direct Binder ContentProvider I/O");
        } catch (Exception | LinkageError e) {
            iActivityManager = null;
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

    private static Method clipboardMethod(String name) throws NoSuchMethodException {
        for (Method m : iClipboard.getClass().getMethods()) {
            if (m.getName().equals(name)) return m;
        }
        throw new NoSuchMethodException(name);
    }

    static final class ClipboardArgs {
        /**
         * Android 10 to 13 take (package, user), some later builds add an attribution tag, and
         * Android 14 adds a device id. In every version the package is the first string, the tag
         * the second and may be null, and user 0 and device 0 are the defaults.
         */
        static Object[] build(Class<?>[] types, Object subject) {
            Object[] args = new Object[types.length];
            boolean hasPackage = false;
            for (int i = 0; i < types.length; i++) {
                if (types[i] == int.class) {
                    args[i] = 0;
                } else if (types[i] == String.class) {
                    args[i] = hasPackage ? null : CALLING_PKG;
                    hasPackage = true;
                } else {
                    args[i] = subject;
                }
            }
            return args;
        }
    }

    private static Object callClipboard(Method m, Object subject) throws ReflectiveOperationException {
        return m.invoke(iClipboard, ClipboardArgs.build(m.getParameterTypes(), subject));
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
        if (iActivityManager == null || attributionSource == null) return null; // then the command line does it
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
        callClipboard(mAddListener, listener);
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
                        byte[] bytes = readFileBytes(f);
                        if (bytes.length > 0 && bytes.length <= MAX_BYTES) {
                            log("Auto-screenshot detected: " + path + " (" + (bytes.length / 1024) + " KB)");
                            pushToPeers("image", mime, path, bytes, "Screenshot: " + path, false);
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
            ClipData clip = (ClipData) callClipboard(mGetPrimaryClip, null);
            if (clip == null || clip.getItemCount() == 0) return;

            ClipData.Item item = clip.getItemAt(0);
            ClipDescription desc = clip.getDescription();
            boolean secret = desc != null && desc.getExtras() != null && desc.getExtras().getBoolean(SENSITIVE);
            if (skipSensitive && secret) {
                log("Not sent: marked as sensitive");
                return;
            }
            if (clip.getItemCount() > 1) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    if (clip.getItemAt(i).getUri() != null) {
                        log("Not sent: several files were copied at once");
                        return;
                    }
                }
            }

            // 1. Check URI (image/screenshot/video/file)
            Uri uri = item.getUri();
            if (uri != null) {
                byte[] bytes = readUriBytes(uri);
                if (bytes != null && bytes.length > 0 && bytes.length <= MAX_BYTES) {
                    String mime = (desc != null && desc.getMimeTypeCount() > 0) ? desc.getMimeType(0) : "application/octet-stream";
                    String ctype = mime.startsWith("image/") ? "image" : "file";
                    String ext = extForMime(mime);
                    String name = "phone_" + (System.currentTimeMillis() / 1000) + "." + ext;
                    pushToPeers(ctype, mime, name, bytes, name, secret);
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
                        pushToPeers("text", "text/plain", "clip.txt", data, text, secret);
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
                    return readFileBytes(f);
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
                                        byte[] data = ClipPeer.readAtMost(is, MAX_BYTES);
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
                byte[] data = ClipPeer.readAtMost(p.getInputStream(), MAX_BYTES);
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

    private static void pushToPeers(String type, String mime, String name, byte[] data, String preview,
                                    boolean secret) {
        if (paused || isRecent(recentFromPeer, ClipProto.sha256Hex(data))) return;
        ClipPeer.Item item = new ClipPeer.Item(type, mime, name, data, preview, secret);
        for (ClipPeer p : peers.values()) p.offer(item);
    }

    // MARK: - Computers

    private static final ClipPeer.Host PEER_HOST = new ClipPeer.Host() {
        private long screenOffSince = -1;

        @Override
        public boolean isPaused() {
            return paused;
        }

        /** Stops polling after 15 s with the screen off; the latest clip arrives on wake-up. */
        @Override
        public synchronized boolean isAwake() {
            if (isScreenOn()) {
                screenOffSince = -1;
                return true;
            }
            if (screenOffSince < 0) screenOffSince = ClipPeer.nowMs();
            return ClipPeer.nowMs() - screenOffSince < 15_000;
        }

        @Override
        public void onClip(ClipPeer peer, ClipPeer.Item item, boolean fresh) {
            if (item.data.length == 0) return;
            String name = new File(item.name).getName().replaceAll("[^a-zA-Z0-9._ -]", "_").trim();
            if (name.isEmpty() || name.equals(".") || name.equals("..")) name = "clip.bin";
            markRecent(recentFromPeer, ClipProto.sha256Hex(item.data));
            applyIncomingClip(item, name, peer.id);
            if (!fresh) return;
            // Computers with the same token sync by themselves; the others meet only here.
            String preview = item.type.equals("text") ? new String(item.data, StandardCharsets.UTF_8) : name;
            ClipPeer.Item copy = new ClipPeer.Item(item.type, item.mime, name, item.data, preview, item.secret);
            for (ClipPeer p : peers.values()) {
                if (p.proto != peer.proto && !p.id.equals(peer.id)) p.offer(copy);
            }
        }

        @Override
        public void onSent(ClipPeer peer, ClipPeer.Item item) {
            txCount.incrementAndGet();
            txBytes.addAndGet(item.data.length);
            recordHistory("tx", item.type, item.data.length, item.secret ? HIDDEN : item.preview);
            log("Pushed " + item.type + " (" + item.data.length + " bytes) -> " + peer.id);
        }

        @Override
        public void onStatus(ClipPeer peer) {}

        @Override
        public void log(String s) {
            ClipSyncAndroid.log(s);
        }
    };

    /** Returns an error code for the app, or null. */
    private static synchronized String pair(String token) {
        if (!ClipProto.isToken(token)) return "invalid";
        for (Pairing p : pairings.values()) {
            if (p.token.equals(token)) return "known";
        }
        if (pairings.size() >= MAX_PAIRINGS) return "full";
        try {
            addPairing(token);
        } catch (GeneralSecurityException e) {
            return "invalid";
        }
        savePairings();
        return null;
    }

    private static synchronized void unpair(String tag) {
        if (pairings.remove(tag) == null) return;
        peers.values().removeIf(p -> {
            if (!p.proto.tag.equals(tag)) return false;
            p.close();
            return true;
        });
        savePairings();
        savePeers();
        log("Removed pairing " + tag);
    }

    private static void addPairing(String token) throws GeneralSecurityException {
        Pairing p = new Pairing(token);
        pairings.put(p.proto.tag, p);
    }

    private static void savePairings() {
        StringBuilder sb = new StringBuilder();
        for (Pairing p : pairings.values()) sb.append(p.token).append('\n');
        writeFile("tokens", sb.toString());
    }

    private static synchronized void addPeer(ClipProto proto, String id, String ip, int port) {
        if (!pairings.containsKey(proto.tag)) return; // removed meanwhile
        String key = proto.tag + " " + id;
        ClipPeer known = peers.get(key);
        if (known != null) {
            if (known.ip.equals(ip) && known.port == port) return;
            known.moveTo(ip, port);
        } else {
            if (peers.size() >= MAX_PEERS) {
                // Make room by forgetting a computer that is gone.
                for (Map.Entry<String, ClipPeer> e : peers.entrySet()) {
                    if (!e.getValue().reachable) {
                        peers.remove(e.getKey());
                        e.getValue().close();
                        break;
                    }
                }
                if (peers.size() >= MAX_PEERS) return;
            }
            ClipPeer p = new ClipPeer(id, ip, port, proto, PEER_HOST);
            peers.put(key, p);
            p.start();
        }
        log("Computer " + id + " is at " + ip + ":" + port);
        savePeers();
        dropReplaced(proto, id);
    }

    /** A computer that got a new token and was paired again leaves its old pairing behind. */
    private static void dropReplaced(ClipProto proto, String id) {
        for (ClipPeer old : peers.values()) {
            if (old.proto == proto || !old.id.equals(id) || !old.wrongToken) continue;
            String tag = old.proto.tag;
            boolean shared = false;
            for (ClipPeer p : peers.values()) shared |= p != old && p.proto.tag.equals(tag);
            if (!shared) {
                unpair(tag);
            } else if (peers.remove(tag + " " + id, old)) {
                old.close();
                savePeers();
            }
        }
    }

    private static synchronized void forgetPeers() {
        for (ClipPeer p : peers.values()) p.close();
        peers.clear();
        savePeers();
    }

    private static void savePeers() {
        StringBuilder sb = new StringBuilder();
        for (ClipPeer p : peers.values()) {
            sb.append(p.proto.tag).append(' ').append(p.ip).append(' ').append(p.port).append(' ').append(p.id).append('\n');
        }
        writeFile("peers", sb.toString());
    }

    private static void loadPeers() {
        for (String line : readFile("peers").split("\n")) {
            String[] f = line.split(" ", 4);
            Pairing pairing = pairings.get(f[0]);
            if (f.length != 4 || pairing == null) continue;
            try {
                addPeer(pairing.proto, f[3], f[1], Integer.parseInt(f[2]));
            } catch (NumberFormatException ignored) {}
        }
    }

    private static boolean needsProbe(ClipProto proto) {
        for (ClipPeer p : peers.values()) {
            if (p.proto == proto && p.reachable) return false;
        }
        return true;
    }

    /**
     * A computer is trusted only when it answers our own random probe. Beacons merely hint
     * where to probe, so a recorded beacon cannot redirect clips to another address.
     */
    private static void startDiscovery() {
        forever("Discovery", () -> {
            try (DatagramSocket sock = new DatagramSocket(null)) {
                sock.setReuseAddress(true);
                sock.setBroadcast(true);
                sock.setSoTimeout(3000);
                sock.bind(new InetSocketAddress(DISC_PORT));
                byte[] buf = new byte[1024];
                byte[] nonce = ClipProto.random(ClipProto.DISC_NONCE_LEN);
                byte[] oldNonce = nonce;
                long nonceMadeMs = ClipPeer.nowMs();
                long lastProbeMs = nonceMadeMs - 10_000;
                while (true) {
                    long now = ClipPeer.nowMs();
                    if (now - nonceMadeMs > 10_000) {
                        oldNonce = nonce;
                        nonce = ClipProto.random(ClipProto.DISC_NONCE_LEN);
                        nonceMadeMs = now;
                    }
                    if (now - lastProbeMs > 4000) {
                        lastProbeMs = now;
                        for (Pairing p : pairings.values()) {
                            if (needsProbe(p.proto)) {
                                sendProbe(sock, p.proto, nonce, InetAddress.getByName("255.255.255.255"), DISC_PORT);
                            }
                        }
                    }
                    DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                    try {
                        sock.receive(pkt);
                    } catch (SocketTimeoutException e) {
                        continue;
                    }
                    String ip = pkt.getAddress().getHostAddress();
                    ClipProto proto = null;
                    ClipProto.Announce a = null;
                    for (Pairing p : pairings.values()) {
                        proto = p.proto;
                        a = proto.parseAnnounce(buf, pkt.getLength());
                        if (a != null) break;
                    }
                    if (a == null) {
                        if (ClipProto.looksLikeBeacon(buf, pkt.getLength())) {
                            strangerIp = ip;
                            strangerSeenMs = ClipPeer.nowMs();
                        }
                    } else if (!a.isReply) {
                        ClipPeer known = peers.get(proto.tag + " " + a.id);
                        if (known == null || !known.ip.equals(ip) || known.port != a.port) {
                            sendProbe(sock, proto, nonce, pkt.getAddress(), pkt.getPort());
                        }
                    } else if (Arrays.equals(a.nonce, nonce) || Arrays.equals(a.nonce, oldNonce)) {
                        addPeer(proto, a.id, ip, a.port);
                    }
                }
            }
        });
    }

    private static void sendProbe(DatagramSocket sock, ClipProto proto, byte[] nonce, InetAddress to, int port)
            throws Exception {
        byte[] probe = proto.probe(nonce);
        try {
            sock.send(new DatagramPacket(probe, probe.length, to, port));
        } catch (IOException ignored) {} // no network right now
    }

    private static void applyIncomingClip(ClipPeer.Item item, String safeName, String from) {
        String ctype = item.type, mime = item.mime;
        byte[] body = item.data;
        try {
            if ("text".equals(ctype)) {
                String text = new String(body, StandardCharsets.UTF_8);
                ClipData cd = ClipData.newPlainText("ClipSync", text);
                if (item.secret) {
                    PersistableBundle extras = new PersistableBundle();
                    extras.putBoolean(SENSITIVE, true);
                    cd.getDescription().setExtras(extras);
                }
                callClipboard(mSetPrimaryClip, cd);
                rxCount.incrementAndGet();
                rxBytes.addAndGet(body.length);
                recordHistory("rx", "text", body.length, item.secret ? HIDDEN : text);
                log("Received text (" + text.length() + " chars) from " + from);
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
                    markRecent(recentFromPeer, ClipProto.sha256Hex(body)); // saving may have taken seconds
                    callClipboard(mSetPrimaryClip, cd);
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

    private static byte[] readFileBytes(File f) throws IOException {
        try (InputStream in = new FileInputStream(f)) {
            return readAll(in);
        }
    }

    private static byte[] readAll(InputStream in) throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[65536];
        int n;
        while ((n = in.read(buf)) > 0) baos.write(buf, 0, n);
        return baos.toByteArray();
    }
}
