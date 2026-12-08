// Android ke andar chalta hai (`app_process`): launcher wali har app ka naam, version aur icon.
// PackageManager khud adaptive/vector/webp icons ko render karta hai, isliye har app ka asli icon.
//
// Output, ek line per app:  package <TAB> system(0|1) <TAB> version <TAB> base64(label) <TAB> base64(png)
// Aakhri line "END <count>". Build: `scripts/build-guest-helper.sh` (dex commit hota hai).

import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.os.Looper;
import android.util.Base64;

import java.io.ByteArrayOutputStream;
import java.util.HashSet;
import java.util.List;

public final class SarvadrishtiApps {
    private static final int SIZE = 128;

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        Class<?> at = Class.forName("android.app.ActivityThread");
        Object thread = at.getMethod("systemMain").invoke(null);
        Context ctx = (Context) at.getMethod("getSystemContext").invoke(thread);
        PackageManager pm = ctx.getPackageManager();
        Intent launcher = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
        List<ResolveInfo> found = pm.queryIntentActivities(launcher, 0);
        HashSet<String> seen = new HashSet<>();
        int count = 0;
        for (ResolveInfo r : found) {
            String pkg = r.activityInfo.packageName;
            if (!seen.add(pkg)) {
                continue;
            }
            try {
                ApplicationInfo ai = r.activityInfo.applicationInfo;
                boolean system = (ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0;
                PackageInfo pi = pm.getPackageInfo(pkg, 0);
                String label = String.valueOf(ai.loadLabel(pm));
                Drawable icon = ai.loadIcon(pm);
                Bitmap bmp = Bitmap.createBitmap(SIZE, SIZE, Bitmap.Config.ARGB_8888);
                icon.setBounds(0, 0, SIZE, SIZE);
                icon.draw(new Canvas(bmp));
                ByteArrayOutputStream png = new ByteArrayOutputStream();
                bmp.compress(Bitmap.CompressFormat.PNG, 100, png);
                String version = String.valueOf(pi.versionName).replace('\t', ' ').replace('\n', ' ');
                System.out.println(pkg + "\t" + (system ? 1 : 0) + "\t" + version + "\t"
                        + Base64.encodeToString(label.getBytes("UTF-8"), Base64.NO_WRAP) + "\t"
                        + Base64.encodeToString(png.toByteArray(), Base64.NO_WRAP));
                count++;
            } catch (Exception e) {
                System.err.println("skip " + pkg + ": " + e);
            }
        }
        System.out.println("END " + count);
        System.out.flush();
        System.exit(0);
    }
}
