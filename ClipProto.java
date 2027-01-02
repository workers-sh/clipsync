import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Arrays;
import java.util.Map;
import java.util.TreeMap;
import javax.crypto.Cipher;
import javax.crypto.Mac;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.PBEKeySpec;
import javax.crypto.spec.SecretKeySpec;

/**
 * ClipSync protocol v2: everything on the wire is authenticated and encrypted with keys
 * derived from the shared token. The token itself is never sent.
 *
 * Plain Java without Android classes, so it can be tested on a desktop JVM.
 * Must stay in step with desktop/src/proto.rs; both sides check the same vectors.
 */
final class ClipProto {
    static final int MAX_BYTES = 25 * 1024 * 1024;
    static final int MAX_FRAME = MAX_BYTES + 16 * 1024;
    static final int NONCE_LEN = 12;
    static final int DISC_NONCE_LEN = 16;
    private static final int TAG_LEN = 16;
    private static final int MAC_LEN = 32;
    private static final SecureRandom RANDOM = new SecureRandom();

    /** Names the pairing without revealing its token. */
    final String tag;
    private final byte[] disc;
    private final byte[] auth;
    private final byte[] req;
    private final byte[] resp;

    static final class Frame {
        final Map<String, String> header = new TreeMap<>();
        byte[] data = new byte[0];

        Frame put(String key, Object value) {
            header.put(key, String.valueOf(value));
            return this;
        }

        String get(String key, String fallback) {
            String v = header.get(key);
            return v == null ? fallback : v;
        }

        long getLong(String key) throws IOException {
            try {
                return Long.parseLong(get(key, ""));
            } catch (NumberFormatException e) {
                throw new IOException("bad field " + key);
            }
        }
    }

    /** A computer that announced itself or answered a probe. */
    static final class Announce {
        boolean isReply;
        byte[] nonce;
        int port;
        String id;
    }

    ClipProto(String token) throws GeneralSecurityException {
        byte[] master = SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256")
                .generateSecret(new PBEKeySpec(token.toCharArray(), utf8("clipsync-v2"), 100_000, 256))
                .getEncoded();
        disc = hmac(master, utf8("disc"));
        auth = hmac(master, utf8("auth"));
        req = hmac(master, utf8("req"));
        resp = hmac(master, utf8("resp"));
        tag = hex(hmac(master, utf8("tag"))).substring(0, 12);
    }

    /** The same rules as on the computer: long enough, and not the default that 1.x shipped with. */
    static boolean isToken(String s) {
        return s.matches("[a-zA-Z0-9._-]{16,256}") && !s.equals("clipsync-local-secret");
    }

    static byte[] utf8(String s) {
        return s.getBytes(StandardCharsets.UTF_8);
    }

    static byte[] random(int len) {
        byte[] b = new byte[len];
        RANDOM.nextBytes(b);
        return b;
    }

    static String hex(byte[] data) {
        StringBuilder sb = new StringBuilder(data.length * 2);
        for (byte b : data) {
            sb.append(Character.forDigit((b >> 4) & 15, 16)).append(Character.forDigit(b & 15, 16));
        }
        return sb.toString();
    }

    static String sha256Hex(byte[] data) {
        try {
            return hex(MessageDigest.getInstance("SHA-256").digest(data));
        } catch (GeneralSecurityException e) {
            throw new IllegalStateException(e);
        }
    }

    private static byte[] hmac(byte[] key, byte[]... parts) throws GeneralSecurityException {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(key, "HmacSHA256"));
        for (byte[] p : parts) mac.update(p);
        return mac.doFinal();
    }

    /** Lets the computer reject strangers before it reads the body. */
    byte[] authMac(String op, byte[] nonce, int len) throws GeneralSecurityException {
        return hmac(auth, utf8(op + "|"), nonce, utf8(String.valueOf(len)));
    }

    byte[] sealRequest(String op, byte[] nonce, Frame f) throws GeneralSecurityException {
        StringBuilder head = new StringBuilder();
        for (Map.Entry<String, String> e : f.header.entrySet()) {
            head.append(e.getKey()).append('=').append(e.getValue().replaceAll("[\\r\\n]", " ")).append('\n');
        }
        byte[] h = utf8(head.toString());
        Cipher c = cipher(Cipher.ENCRYPT_MODE, req, nonce, 0, utf8("req|" + op));
        byte[] out = new byte[NONCE_LEN + 4 + h.length + f.data.length + TAG_LEN];
        System.arraycopy(nonce, 0, out, 0, NONCE_LEN);
        ByteBuffer.wrap(out).putInt(NONCE_LEN, h.length);
        System.arraycopy(h, 0, out, NONCE_LEN + 4, h.length);
        System.arraycopy(f.data, 0, out, NONCE_LEN + 4 + h.length, f.data.length);
        byte[] sealed = c.doFinal(out, NONCE_LEN, out.length - NONCE_LEN - TAG_LEN);
        System.arraycopy(sealed, 0, out, NONCE_LEN, sealed.length);
        return out;
    }

    Frame openResponse(String op, byte[] reqNonce, byte[] body) throws GeneralSecurityException, IOException {
        if (body.length < NONCE_LEN + 4 + TAG_LEN) throw new IOException("short response");
        byte[] prefix = utf8("resp|" + op + "|");
        byte[] aad = Arrays.copyOf(prefix, prefix.length + reqNonce.length);
        System.arraycopy(reqNonce, 0, aad, prefix.length, reqNonce.length);
        byte[] text = cipher(Cipher.DECRYPT_MODE, resp, body, 0, aad)
                .doFinal(body, NONCE_LEN, body.length - NONCE_LEN);
        int headLen = ByteBuffer.wrap(text).getInt();
        if (headLen < 0 || headLen > text.length - 4) throw new IOException("bad response");
        Frame f = new Frame();
        for (String line : new String(text, 4, headLen, StandardCharsets.UTF_8).split("\n")) {
            int eq = line.indexOf('=');
            if (eq > 0) f.header.put(line.substring(0, eq), line.substring(eq + 1));
        }
        f.data = Arrays.copyOfRange(text, 4 + headLen, text.length);
        return f;
    }

    private static Cipher cipher(int mode, byte[] key, byte[] nonce, int off, byte[] aad)
            throws GeneralSecurityException {
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(mode, new SecretKeySpec(key, "AES"), new GCMParameterSpec(TAG_LEN * 8, nonce, off, NONCE_LEN));
        c.updateAAD(aad);
        return c;
    }

    byte[] probe(byte[] nonce) throws GeneralSecurityException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        out.write(utf8("CS2P"), 0, 4);
        out.write(nonce, 0, nonce.length);
        out.write(hmac(disc, out.toByteArray()), 0, MAC_LEN);
        return out.toByteArray();
    }

    static boolean looksLikeBeacon(byte[] pkt, int len) {
        return len > 4 && pkt[0] == 'C' && pkt[1] == 'S' && pkt[2] == '2' && pkt[3] == 'B';
    }

    /** Returns null unless the packet is an announcement made with our token. */
    Announce parseAnnounce(byte[] pkt, int len) throws GeneralSecurityException {
        int fixed = 4 + DISC_NONCE_LEN + 2 + 1;
        if (len < fixed + MAC_LEN) return null;
        String magic = new String(pkt, 0, 4, StandardCharsets.ISO_8859_1);
        if (!magic.equals("CS2B") && !magic.equals("CS2R")) return null;
        int idLen = pkt[fixed - 1] & 0xff;
        if (len != fixed + idLen + MAC_LEN) return null;
        byte[] mac = Arrays.copyOfRange(pkt, len - MAC_LEN, len);
        if (!MessageDigest.isEqual(mac, hmac(disc, Arrays.copyOf(pkt, len - MAC_LEN)))) return null;
        Announce a = new Announce();
        a.isReply = magic.equals("CS2R");
        a.nonce = Arrays.copyOfRange(pkt, 4, 4 + DISC_NONCE_LEN);
        a.port = ByteBuffer.wrap(pkt).getShort(4 + DISC_NONCE_LEN) & 0xffff;
        a.id = new String(pkt, fixed, idLen, StandardCharsets.UTF_8);
        return a;
    }
}
