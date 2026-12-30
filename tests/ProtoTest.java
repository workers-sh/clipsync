/** Checks the wire format against the same vectors as desktop/src/proto.rs. */
public class ProtoTest {
    static void check(String what, Object expected, Object actual) {
        if (!expected.equals(actual)) throw new AssertionError(what + ": expected " + expected + ", got " + actual);
    }

    public static void main(String[] args) throws Exception {
        ClipProto p = new ClipProto("0123456789abcdef0123456789abcdef");
        byte[] nonce = new byte[12];
        java.util.Arrays.fill(nonce, (byte) 7);
        ClipProto.Frame f = new ClipProto.Frame().put("type", "text").put("name", "a.txt");
        f.data = ClipProto.utf8("привет");
        check("request", "c29938be4c5e826453ef3101fb877df87446e46af8115b185acedf2e78589f50", ClipProto.sha256Hex(p.sealRequest("clip", nonce, f)));
        check("auth", "729b558c776d4af06d7592614a4ce63bb976b110b5c386314230a4a315de96b7", ClipProto.sha256Hex(p.authMac("clip", nonce, 100)));

        byte[] reply = unhex("4353325209090909090909090909090909090909b343027063442db01d8d6e535a1a9f28051b774b6234b5438894745c220234db06db93f95f");
        ClipProto.Announce a = p.parseAnnounce(reply, reply.length);
        check("reply id", "pc", a.id);
        check("reply port", 45891, a.port);
        check("reply kind", true, a.isReply);
        check("reply hash", "b7c1559b97aeade015468df7fea2058e41df059d78f87edd2296baefc333dd38", ClipProto.sha256Hex(reply));
        reply[25] ^= 1;
        check("tampered reply", true, p.parseAnnounce(reply, reply.length) == null);
        check("own probe", true, p.parseAnnounce(p.probe(new byte[16]), 52) == null);

        String[] names = {"a=b\nst=ok", "x"};
        for (String n : names) {
            byte[] sealed = p.sealRequest("clip", nonce, new ClipProto.Frame().put("name", n));
            check("no plain text on the wire", false, new String(sealed, "ISO-8859-1").contains("name="));
        }
        System.out.println("ProtoTest ok");
    }

    static byte[] unhex(String s) {
        byte[] b = new byte[s.length() / 2];
        for (int i = 0; i < b.length; i++) b[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        return b;
    }
}
