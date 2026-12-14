package com.androiduse;

import android.content.Context;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Looper;
import org.json.JSONObject;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;

/** Short-lived ADB shell reader. No service, UI automation, or account access. */
public final class PackageInfoReader {
    public static void main(String[] args) throws Exception {
        if (Looper.getMainLooper() == null) Looper.prepareMainLooper();
        Class<?> activityThread = Class.forName("android.app.ActivityThread");
        Object thread = activityThread.getMethod("systemMain").invoke(null);
        Context context = (Context) activityThread.getMethod("getSystemContext").invoke(thread);
        PackageManager pm = context.getPackageManager();
        SimpleDateFormat date = new SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.ROOT);
        Iterable<PackageInfo> packages = args.length == 0
            ? pm.getInstalledPackages(0)
            : java.util.Collections.singletonList(pm.getPackageInfo(args[0], 0));
        for (PackageInfo p : packages) {
            ApplicationInfo app = p.applicationInfo;
            if (app == null) continue;
            JSONObject row = new JSONObject();
            row.put("package", p.packageName);
            row.put("version_code", Build.VERSION.SDK_INT >= 28 ? p.getLongVersionCode() : p.versionCode);
            row.put("version_name", p.versionName);
            if (p.firstInstallTime > 0) row.put("first_install_time", date.format(new Date(p.firstInstallTime)));
            if (p.lastUpdateTime > 0) row.put("last_update_time", date.format(new Date(p.lastUpdateTime)));
            try {
                CharSequence label = app.loadLabel(pm);
                if (label != null) row.put("label", label.toString());
            } catch (RuntimeException unavailable) {
                // A removed or unavailable split must not discard other packages.
            }
            System.out.println(row.toString());
        }
    }
}
