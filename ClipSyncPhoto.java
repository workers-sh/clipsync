import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import java.io.ByteArrayOutputStream;
import java.util.Base64;

/** Prints a photo as a small base64 JPEG, so that the WebUI can look for a QR code in it. */
public class ClipSyncPhoto {
    private static final int MAX_SIDE = 1600;

    public static void main(String[] args) {
        BitmapFactory.Options o = new BitmapFactory.Options();
        o.inJustDecodeBounds = true;
        BitmapFactory.decodeFile(args[0], o);
        o.inJustDecodeBounds = false;
        o.inSampleSize = 1;
        while (Math.max(o.outWidth, o.outHeight) / o.inSampleSize > MAX_SIDE) o.inSampleSize *= 2;
        Bitmap b = BitmapFactory.decodeFile(args[0], o);
        if (b == null) System.exit(1); // not an image, or still being written
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        b.compress(Bitmap.CompressFormat.JPEG, 80, out);
        System.out.println(Base64.getEncoder().encodeToString(out.toByteArray()));
        System.out.flush();
        System.exit(0);
    }
}
