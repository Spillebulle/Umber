package io.github.spillebulle.umber;

import android.app.NativeActivity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.SharedPreferences;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.SystemClock;
import android.provider.OpenableColumns;
import android.util.Log;
import android.view.InputDevice;
import android.view.View;
import android.widget.Toast;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * The half of Umber that only Java can do: pickers, links and the installer.
 *
 * The other half is crates/umber-app/src/android.rs, which calls the public
 * methods here by name. packaging/android/check.sh is what notices when the two
 * stop agreeing.
 *
 * Android answers a picker with an address only a ContentResolver can read, and
 * every reader and writer in Umber wants a path. So a picked file is copied into
 * Umber's own storage, the copy's path is what Rust is told, and "originals"
 * remembers which address each copy stands for. deliver() is the way back out.
 */
public final class UmberActivity extends NativeActivity {
    private static final String TAG = "umber";
    private static final int OPEN = 1;
    private static final int CREATE = 2;

    private static final int READ = Intent.FLAG_GRANT_READ_URI_PERMISSION;
    private static final int WRITE = Intent.FLAG_GRANT_WRITE_URI_PERMISSION;

    /** How long a copy is kept after it was last written. Two weeks. */
    private static final long KEEP_MILLIS = 14L * 24 * 60 * 60 * 1000;

    /** Guards "result", which is written here and taken by the Rust thread. */
    private final Object lock = new Object();

    /** Held for the length of a copy out: a save and an autosave are two threads. */
    private final Object delivering = new Object();

    /** The paths picked, one per line. Empty for "cancelled", null for "not yet". */
    private String result;

    /** What a created file's name may end in. The first is what it is given. */
    private String[] extensions = new String[0];

    @Override
    protected void onCreate(Bundle state) {
        prune();
        super.onCreate(state);
        hideBars();
        // Android otherwise saves up what the pen did since the last frame and
        // hands it over as one event carrying the rest, and winit reads the one.
        // A slow frame then turned a curve into a few straight lines.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().getDecorView().requestUnbufferedDispatch(InputDevice.SOURCE_CLASS_POINTER);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            hideBars();
        }
    }

    /**
     * The process goes with the activity. The Rust event loop can be made once in
     * the life of a process, so an activity started again in this one would be a
     * window with nothing behind it.
     *
     * NativeActivity's own onDestroy is not called. It waits for the Rust thread
     * to end, and that one does not end because Android asks.
     */
    @Override
    @SuppressWarnings("MissingSuperCall")
    protected void onDestroy() {
        // What was unsaved went to the autosave's writer a moment ago, and the
        // window is already gone. isFinishing() cannot tell a drawing put away
        // from the list of recent apps from one the artist closed.
        SystemClock.sleep(2000);
        Process.killProcess(Process.myPid());
    }

    @SuppressWarnings("deprecation")
    private void hideBars() {
        getWindow()
                .getDecorView()
                .setSystemUiVisibility(
                        View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                                | View.SYSTEM_UI_FLAG_FULLSCREEN
                                | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                                | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                                | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                                | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
    }

    // --- called from Rust, on Rust's own threads -----------------------------

    public void pickFiles(String mime, boolean several) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType(mime);
        intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, several);
        ask(intent, OPEN, new String[0]);
    }

    public void createFile(String name, String mime, String extensions) {
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType(mime);
        intent.putExtra(Intent.EXTRA_TITLE, name);
        ask(intent, CREATE, extensions.isEmpty() ? new String[0] : extensions.split(","));
    }

    /** What the last picker answered, once. */
    public String takeResult() {
        synchronized (lock) {
            String taken = result;
            result = null;
            return taken;
        }
    }

    /**
     * Copy a file back to where it was picked. An empty answer is success, and a
     * path outside the copies is already where it belongs.
     *
     * The copy is dated 1970 until it has gone out whole. Recovery offers an
     * autosave that is newer than the artist's own file, and takes that file's
     * date from here, so a copy that never left must not look like a save.
     */
    public String deliver(String path) {
        String original = originals().getString(path, null);
        if (original == null) {
            return path.startsWith(documents().getPath() + "/")
                    ? "Umber no longer knows where that file belongs. Use Save as."
                    : "";
        }
        File copy = new File(path);
        Uri uri = Uri.parse(original);
        try {
            synchronized (delivering) {
                copy.setLastModified(0);
                copyOut(copy, uri);
                copy.setLastModified(System.currentTimeMillis());
            }
            return "";
        } catch (SecurityException e) {
            Log.e(TAG, "no leave to write " + uri, e);
            return "Android only lets Umber read that file. Use Save as to put it somewhere else.";
        } catch (Exception e) {
            Log.e(TAG, "could not write " + uri, e);
            return "The file could not be written: " + e.getMessage();
        }
    }

    public String openUrl(String url) {
        return start(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
    }

    public String copyText(String text) {
        try {
            ((ClipboardManager) getSystemService(CLIPBOARD_SERVICE))
                .setPrimaryClip(ClipData.newPlainText("Umber", text));
            return "";
        } catch (RuntimeException e) {
            Log.e(TAG, "could not copy", e);
            return "Android would not let Umber copy it.";
        }
    }

    public String installApk(String path) {
        if (!new File(path).equals(UpdateProvider.file(this))) {
            return "The update is not where the installer can read it.";
        }
        Intent intent = new Intent(Intent.ACTION_VIEW);
        intent.setDataAndType(UpdateProvider.uri(), UpdateProvider.TYPE);
        intent.addFlags(READ);
        return start(intent);
    }

    // --- the other side of them ----------------------------------------------

    private String start(Intent intent) {
        try {
            startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return "";
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.e(TAG, "could not start " + intent, e);
            return "Nothing on this device can open it.";
        }
    }

    private void ask(Intent intent, int request, String[] extensions) {
        synchronized (lock) {
            result = null;
        }
        runOnUiThread(
                () -> {
                    this.extensions = extensions;
                    try {
                        startActivityForResult(intent, request);
                    } catch (ActivityNotFoundException e) {
                        Log.e(TAG, "no picker", e);
                        say("This device has no file picker.");
                        answer("");
                    }
                });
    }

    private void answer(String paths) {
        synchronized (lock) {
            result = paths;
        }
    }

    private void say(String text) {
        runOnUiThread(() -> Toast.makeText(this, text, Toast.LENGTH_LONG).show());
    }

    @Override
    protected void onActivityResult(int request, int code, Intent data) {
        super.onActivityResult(request, code, data);
        if (request != OPEN && request != CREATE) {
            return;
        }
        List<Uri> picked = new ArrayList<>();
        if (code == RESULT_OK && data != null) {
            ClipData several = data.getClipData();
            if (several != null) {
                for (int i = 0; i < several.getItemCount(); i++) {
                    picked.add(several.getItemAt(i).getUri());
                }
            } else if (data.getData() != null) {
                picked.add(data.getData());
            }
        }
        String[] wanted = extensions;
        // A file picked from the cloud is downloaded by the read, so not here:
        // this is the thread Android watches.
        new Thread(() -> answer(takeIn(picked, request == CREATE, wanted)), "umber-picked")
                .start();
    }

    private String takeIn(List<Uri> picked, boolean created, String[] extensions) {
        StringBuilder paths = new StringBuilder();
        for (Uri uri : picked) {
            try {
                keepLeave(uri);
                File copy = place(localName(uri, created, extensions));
                if (!created) {
                    copyIn(uri, copy);
                }
                originals().edit().putString(copy.getPath(), uri.toString()).commit();
                paths.append(copy.getPath()).append('\n');
            } catch (Exception e) {
                Log.e(TAG, "could not take in " + uri, e);
                say("That file could not be read.");
            }
        }
        return paths.toString();
    }

    /** Ask to go on reaching the file after a restart. Not every provider agrees. */
    private void keepLeave(Uri uri) {
        for (int flags : new int[] {READ | WRITE, READ}) {
            try {
                getContentResolver().takePersistableUriPermission(uri, flags);
                return;
            } catch (SecurityException e) {
                Log.i(TAG, "no lasting leave to " + uri + " with " + flags);
            }
        }
    }

    /**
     * What to call the copy.
     *
     * Rust reads a format off the extension and puts one on a name that has
     * none, which would be a different path from the one remembered here. So a
     * created file's copy is given the extension before Rust ever sees it.
     */
    private String localName(Uri uri, boolean created, String[] extensions) {
        String name = null;
        String[] columns = {OpenableColumns.DISPLAY_NAME};
        try (Cursor cursor = getContentResolver().query(uri, columns, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                name = cursor.getString(0);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "no name for " + uri, e);
        }
        name = name == null ? "" : name.replaceAll("[\\p{Cntrl}/\\\\]", "_").trim();
        // 255 bytes is the limit, and a save writes a neighbour with a longer
        // name. Cut from the front, because the end carries the extension.
        while (name.getBytes(StandardCharsets.UTF_8).length > 180) {
            name = name.substring(name.offsetByCodePoints(0, 1));
        }
        if (name.isEmpty() || name.equals(".") || name.equals("..")) {
            name = "untitled";
        }
        if (!created || extensions.length == 0) {
            return name;
        }
        String lower = name.toLowerCase(Locale.ROOT);
        for (String extension : extensions) {
            if (lower.endsWith("." + extension)) {
                return name;
            }
        }
        return name + "." + extensions[0];
    }

    /** A directory of its own for each copy, so the file can keep its name. */
    private File place(String name) throws IOException {
        File root = documents();
        for (int n = 1; ; n++) {
            File dir = new File(root, Integer.toString(n));
            if (dir.mkdirs()) {
                return new File(dir, name);
            }
            if (!dir.exists()) {
                throw new IOException("no room for " + dir);
            }
        }
    }

    private void copyIn(Uri uri, File copy) throws IOException {
        try (InputStream in = getContentResolver().openInputStream(uri);
                OutputStream out = new FileOutputStream(copy)) {
            if (in == null) {
                throw new FileNotFoundException(uri.toString());
            }
            pour(in, out);
        }
    }

    private void copyOut(File copy, Uri uri) throws IOException {
        ContentResolver resolver = getContentResolver();
        ParcelFileDescriptor file;
        try {
            // "wt", because plain "w" leaves the old file's tail behind a
            // shorter new one.
            file = resolver.openFileDescriptor(uri, "wt");
        } catch (IllegalArgumentException | UnsupportedOperationException e) {
            file = resolver.openFileDescriptor(uri, "rwt");
        }
        if (file == null) {
            throw new FileNotFoundException(uri.toString());
        }
        try (InputStream in = new FileInputStream(copy);
                OutputStream out = new ParcelFileDescriptor.AutoCloseOutputStream(file)) {
            pour(in, out);
        }
    }

    private static void pour(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[256 * 1024];
        for (int n = in.read(buffer); n >= 0; n = in.read(buffer)) {
            out.write(buffer, 0, n);
        }
        out.flush();
    }

    // --- the copies ----------------------------------------------------------

    private File documents() {
        return new File(getFilesDir(), "documents");
    }

    /** Local path to the address it stands for. */
    private SharedPreferences originals() {
        return getSharedPreferences("originals", MODE_PRIVATE);
    }

    /**
     * Give back the copies nobody has written for a long time. The file the
     * artist keeps is the one at the address, which this never touches.
     */
    private void prune() {
        File[] dirs = documents().listFiles();
        if (dirs == null) {
            return;
        }
        long oldest = System.currentTimeMillis() - KEEP_MILLIS;
        SharedPreferences originals = originals();
        SharedPreferences.Editor edit = originals.edit();
        Set<String> gone = new HashSet<>();
        for (File dir : dirs) {
            File[] found = dir.listFiles();
            File[] files = found == null ? new File[0] : found;
            boolean old = dir.lastModified() < oldest;
            for (File file : files) {
                old &= file.lastModified() < oldest;
            }
            if (!old) {
                continue;
            }
            for (File file : files) {
                String uri = originals.getString(file.getPath(), null);
                if (uri != null) {
                    gone.add(uri);
                    edit.remove(file.getPath());
                }
                file.delete();
            }
            dir.delete();
        }
        edit.commit();
        // One file may have been picked more than once, and a copy that stays
        // still needs the leave.
        gone.removeAll(originals.getAll().values());
        for (String uri : gone) {
            giveBackLeave(Uri.parse(uri));
        }
    }

    private void giveBackLeave(Uri uri) {
        try {
            getContentResolver().releasePersistableUriPermission(uri, READ | WRITE);
        } catch (SecurityException e) {
            Log.i(TAG, "no leave held for " + uri);
        }
    }
}
