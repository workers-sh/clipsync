import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.util.Arrays;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

/** Plays the phone against a running desktop daemon; driven by tests/e2e.py and tests/gui.py. */
public class E2E {
    static volatile boolean paused;
    static final LinkedBlockingQueue<String> events = new LinkedBlockingQueue<>();

    static final ClipPeer.Host HOST = new ClipPeer.Host() {
        public boolean isPaused() { return paused; }
        public boolean isAwake() { return true; }
        public void onClip(ClipPeer p, ClipPeer.Item i, boolean fresh) {
            events.add("clip " + i.type + " " + (i.type.equals("text")
                    ? new String(i.data, java.nio.charset.StandardCharsets.UTF_8)
                    : i.name + " " + ClipProto.sha256Hex(i.data)));
        }
        public void onSent(ClipPeer p, ClipPeer.Item i) { events.add("sent " + i.name); }
        public void onStatus(ClipPeer p) { events.add("status " + p.reachable + " " + p.wrongToken); }
        public void log(String s) { System.err.println("  peer: " + s); }
    };

    static ClipProto.Announce discover(ClipProto proto) throws Exception {
        try (DatagramSocket s = new DatagramSocket()) {
            s.setSoTimeout(2000);
            byte[] nonce = ClipProto.random(ClipProto.DISC_NONCE_LEN);
            byte[] probe = proto.probe(nonce);
            s.send(new DatagramPacket(probe, probe.length, InetAddress.getLoopbackAddress(), 45890));
            DatagramPacket pkt = new DatagramPacket(new byte[512], 512);
            try {
                s.receive(pkt);
            } catch (java.net.SocketTimeoutException e) {
                return null;
            }
            ClipProto.Announce a = proto.parseAnnounce(pkt.getData(), pkt.getLength());
            return a != null && a.isReply && Arrays.equals(a.nonce, nonce) ? a : null;
        }
    }

    /** Commands on stdin: text T | file PATH TYPE MIME | pause | resume; events go to stdout. */
    public static void main(String[] args) throws Exception {
        ClipProto proto = new ClipProto(args[0]);
        ClipProto.Announce a = discover(proto);
        System.out.println(a == null ? "discovery none" : "discovery " + a.id);
        ClipPeer peer = new ClipPeer(a == null ? args[1] : a.id, "127.0.0.1", 45891, proto, HOST);
        ClipPeer.deviceName = "Test Phone";
        peer.start();
        Thread out = new Thread(() -> {
            try {
                while (true) {
                    System.out.println(events.take());
                    System.out.flush();
                }
            } catch (InterruptedException ignored) {}
        });
        out.setDaemon(true);
        out.start();
        java.io.BufferedReader in = new java.io.BufferedReader(new java.io.InputStreamReader(System.in, "UTF-8"));
        String line;
        while ((line = in.readLine()) != null) {
            String[] c = line.split(" ", 2);
            switch (c[0]) {
                case "text":
                    peer.offer(new ClipPeer.Item("text", "text/plain", "clip.txt", ClipProto.utf8(c[1]), c[1], false));
                    break;
                case "file": {
                    String[] f = c[1].split(" ");
                    java.io.File file = new java.io.File(f[0]);
                    peer.offer(new ClipPeer.Item(f[1], f[2], file.getName(),
                            java.nio.file.Files.readAllBytes(file.toPath()), file.getName(), false));
                    break;
                }
                case "pause": paused = true; break;
                case "resume": paused = false; break;
                default: throw new IllegalArgumentException(line);
            }
        }
        TimeUnit.MILLISECONDS.sleep(100);
    }
}
