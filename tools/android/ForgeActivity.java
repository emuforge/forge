// The activity of forge-app's Android apps: Android's NativeActivity, which runs the app's
// library, and what only Java can do for it. tools/android-apk.sh builds it into every APK.
// MPL-2.0, as forge is.
package org.emuforge.app;

import android.app.GameManager;
import android.app.GameState;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import java.util.ArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

public class ForgeActivity extends NativeActivity {
    private static final int PICK = 0x6f70;
    private static final int PICK_FOLDER = 0x6f71;
    private static final int SCAN = 0x6f72;
    private static final int ALLOW = 0x6f73;

    /** What separates the parts of a document's line in listDocuments(): no name has it. */
    private static final String SEPARATOR = "\u001f";

    /** What the folder picker gave: null while it is open, "" when nothing was picked, or else
     *  the tree's address. */
    private volatile String pickedFolder = "";

    /** What the picker gave: null while it is open, "" when nothing was picked, or else the
     *  file's name. */
    private volatile String picked = "";

    /** What the camera's screen read: null while it is open, "" for nothing. */
    private volatile String scanned = "";

    /** The file that was picked last. */
    private volatile Uri pickedUri;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Window window = getWindow();
        if (window != null) {
            WindowManager.LayoutParams params = window.getAttributes();
            params.layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(params);
            window.setDecorFitsSystemWindows(false);
        }
    }

    /** Prevent Android's PhoneFallbackEventHandler from turning gamepad B into system Back. */
    private static boolean isGamepadKey(int keyCode, KeyEvent event) {
        if (KeyEvent.isGamepadButton(keyCode)) {
            return true;
        }
        int src = event.getSource();
        return (src & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD
                || (src & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK;
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (isGamepadKey(keyCode, event)) {
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        if (isGamepadKey(keyCode, event)) {
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    /** Physical pixels per Android dp (e.g. 2.625 at 420 dpi, 1.0 at 160 dpi). */
    public float displayScale() {
        try {
            float density = getResources().getDisplayMetrics().density;
            return density > 0.0f ? density : 1.0f;
        } catch (Exception e) {
            return 1.0f;
        }
    }

    /** Whether Android's system night/dark theme is currently enabled. */
    public boolean isDarkMode() {
        try {
            int uiMode = getResources().getConfiguration().uiMode;
            return (uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK)
                    == android.content.res.Configuration.UI_MODE_NIGHT_YES;
        } catch (Exception e) {
            return true;
        }
    }

    /** Safe-area insets [left, top, right, bottom] in physical pixels: the camera's cutout, the
     *  navigation bar, and the status bar while it is shown (the app's theme hides it). */
    public int[] safeInsets() {
        try {
            Window window = getWindow();
            if (window == null) {
                return new int[] {0, 0, 0, 0};
            }
            View decor = window.getDecorView();
            if (decor == null) {
                return new int[] {0, 0, 0, 0};
            }
            WindowInsets wi = decor.getRootWindowInsets();
            if (wi == null) {
                return new int[] {0, 0, 0, 0};
            }
            Insets insets = Insets.max(
                    wi.getInsetsIgnoringVisibility(
                            WindowInsets.Type.navigationBars() | WindowInsets.Type.displayCutout()),
                    wi.getInsets(WindowInsets.Type.statusBars()));
            return new int[] {insets.left, insets.top, insets.right, insets.bottom};
        } catch (Exception e) {
            return new int[] {0, 0, 0, 0};
        }
    }

    /** The system's keyboard, once it was asked for. */
    private Keyboard keyboard;

    /** Opens the system's keyboard, which tells the app's library what is typed (keyboard.rs), or
     *  closes it. With `sends`, Enter sends a line and the keyboard stays. */
    public void showKeyboard(boolean on, boolean sends) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                if (keyboard == null) {
                    if (!on) {
                        return;
                    }
                    try {
                        keyboard = new Keyboard(ForgeActivity.this, library());
                    } catch (Exception e) {
                        return;
                    }
                }
                if (on) {
                    keyboard.open(sends);
                } else {
                    keyboard.close();
                }
            }
        });
    }

    /** Draws the status and the navigation bar's own signs dark, for a light picture under them. */
    public void lightBars(boolean on) {
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                WindowInsetsController bars = getWindow().getInsetsController();
                if (bars != null) {
                    int signs = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                            | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                    bars.setSystemBarsAppearance(on ? signs : 0, signs);
                }
            }
        });
    }

    /** Plain text from Android's clipboard, or empty string when unavailable. */
    public String readClipboard() {
        final AtomicReference<String> out = new AtomicReference<>("");
        Runnable task = new Runnable() {
            @Override
            public void run() {
                try {
                    ClipboardManager cm =
                            (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
                    if (cm != null && cm.hasPrimaryClip()) {
                        ClipData clip = cm.getPrimaryClip();
                        if (clip != null && clip.getItemCount() > 0) {
                            CharSequence text = clip.getItemAt(0).coerceToText(ForgeActivity.this);
                            if (text != null) {
                                out.set(text.toString());
                            }
                        }
                    }
                } catch (Exception e) {
                    // Clipboard may be restricted in background.
                }
            }
        };
        if (Looper.myLooper() == Looper.getMainLooper()) {
            task.run();
            return out.get();
        }
        final CountDownLatch latch = new CountDownLatch(1);
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    task.run();
                } finally {
                    latch.countDown();
                }
            }
        });
        try {
            latch.await(500, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        return out.get();
    }

    /** Connected physical gamepads as "<deviceId>\u001f<name>" lines. */
    public String[] connectedGamepads() {
        try {
            int[] ids = InputDevice.getDeviceIds();
            ArrayList<String> out = new ArrayList<>();
            for (int id : ids) {
                InputDevice dev = InputDevice.getDevice(id);
                if (dev == null || dev.isVirtual()) {
                    continue;
                }
                int src = dev.getSources();
                boolean isPad = (src & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD;
                boolean isJoy = (src & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK;
                if (isPad || isJoy) {
                    String name = dev.getName();
                    out.add(id + SEPARATOR + (name == null ? "Gamepad" : name));
                }
            }
            return out.toArray(new String[0]);
        } catch (Exception e) {
            return new String[0];
        }
    }

    /** Opens the system's file picker. The app reads what it gave with takePicked(), and opens
     *  the file with reopen(), read only, as often as it needs. */
    public void pickFile() {
        picked = null;
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType("*/*");
                try {
                    startActivityForResult(intent, PICK);
                } catch (Exception e) {
                    picked = "";
                }
            }
        });
    }

    /** The picked file, opened again for reading: its descriptor, which the caller owns, or -1. */
    public int reopen() {
        Uri uri = pickedUri;
        if (uri == null) {
            return -1;
        }
        try {
            ParcelFileDescriptor file = getContentResolver().openFileDescriptor(uri, "r");
            return file == null ? -1 : file.detachFd();
        } catch (Exception e) {
            return -1;
        }
    }

    /** null while the picker is open; else what it gave, once. */
    public String takePicked() {
        String answer = picked;
        if (answer != null) {
            picked = "";
        }
        return answer;
    }

    /** Opens the system's folder picker. The app reads what it gave with takePickedFolder(), and
     *  keeps its grant, read only, when it starts again: listDocuments() and openDocument() read
     *  the folder, and releaseFolder() gives the grant back. */
    public void pickFolder() {
        pickedFolder = null;
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
                intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
                try {
                    startActivityForResult(intent, PICK_FOLDER);
                } catch (Exception e) {
                    pickedFolder = "";
                }
            }
        });
    }

    /** null while the folder picker is open; else what it gave, once. */
    public String takePickedFolder() {
        String answer = pickedFolder;
        if (answer != null) {
            pickedFolder = "";
        }
        return answer;
    }

    /** Opens the camera's screen, which reads a QR code, or takes what is in the clipboard. The app
     *  reads what it gave with takeScanned(). */
    public void scanCode(String hint) {
        scanned = null;
        runOnUiThread(new Runnable() {
            @Override
            public void run() {
                try {
                    Intent intent = new Intent();
                    intent.setClassName(getPackageName(), "org.emuforge.app.ScanActivity");
                    intent.putExtra("library", library());
                    intent.putExtra("hint", hint);
                    startActivityForResult(intent, SCAN);
                } catch (Exception e) {
                    scanned = "";
                }
            }
        });
    }

    /** null while the camera's screen is open; else what it gave, once. */
    public String takeScanned() {
        String answer = scanned;
        if (answer != null) {
            scanned = "";
        }
        return answer;
    }

    /** The name of the app's library, or null. */
    public String library() {
        try {
            return getPackageManager().getActivityInfo(getComponentName(), PackageManager.GET_META_DATA)
                    .metaData.getString("android.app.lib_name");
        } catch (PackageManager.NameNotFoundException e) {
            return null;
        }
    }

    /** The answer that is waited for in allowed(). */
    private volatile CountDownLatch asking;

    /** Whether the app may use what a permission is for. The system asks the player where they were
     *  not asked yet, and this waits for the answer: not on the main thread. */
    public boolean allowed(String permission) {
        if (checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
            return true;
        }
        CountDownLatch answer = new CountDownLatch(1);
        asking = answer;
        runOnUiThread(() -> requestPermissions(new String[] {permission}, ALLOW));
        try {
            answer.await();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private void answered() {
        CountDownLatch answer = asking;
        if (answer != null) {
            answer.countDown();
        }
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] names, int[] results) {
        super.onRequestPermissionsResult(request, names, results);
        if (request == ALLOW) {
            answered();
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        updateGameState(true);
    }

    @Override
    protected void onPause() {
        updateGameState(false);
        super.onPause();
    }

    /** Tells Android GameManager (API 33+) when active uninterruptible gameplay is running so
     *  PowerHAL holds sustained CPU/GPU clocks instead of parking emulator threads on low MHz. */
    private void updateGameState(boolean active) {
        if (Build.VERSION.SDK_INT < 33) {
            return;
        }
        try {
            GameManager gm = getSystemService(GameManager.class);
            if (gm != null) {
                int mode = active
                        ? GameState.MODE_GAMEPLAY_UNINTERRUPTIBLE
                        : GameState.MODE_NONE;
                gm.setGameState(new GameState(false, mode));
            }
        } catch (Exception e) {
            // GameManager may be unavailable on custom or restricted builds.
        }
    }

    @Override
    protected void onDestroy() {
        answered();
        super.onDestroy();
    }

    /** The files and folders in a folder of a tree: its top for "", or another folder by its id.
     *  Each is a line of its kind ("d" or "f"), size, time of change in milliseconds, id and
     *  name, by SEPARATOR; null when it cannot be read. */
    public String[] listDocuments(String tree, String folder) {
        try {
            Uri treeUri = Uri.parse(tree);
            String id = folder.isEmpty() ? DocumentsContract.getTreeDocumentId(treeUri) : folder;
            Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, id);
            String[] columns = {
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.COLUMN_SIZE,
                DocumentsContract.Document.COLUMN_LAST_MODIFIED,
            };
            ArrayList<String> all = new ArrayList<>();
            try (Cursor cursor = getContentResolver().query(children, columns, null, null, null)) {
                if (cursor == null) {
                    return null;
                }
                while (cursor.moveToNext()) {
                    String kind = DocumentsContract.Document.MIME_TYPE_DIR.equals(cursor.getString(2))
                            ? "d" : "f";
                    long size = cursor.isNull(3) ? 0 : cursor.getLong(3);
                    long modified = cursor.isNull(4) ? 0 : cursor.getLong(4);
                    String name = cursor.isNull(1) ? "" : cursor.getString(1);
                    all.add(kind + SEPARATOR + size + SEPARATOR + modified + SEPARATOR
                            + cursor.getString(0) + SEPARATOR + name);
                }
            }
            return all.toArray(new String[0]);
        } catch (Exception e) {
            return null;
        }
    }

    /** A file of a tree, by its id, opened for reading: its descriptor, which the caller owns, or
     *  -1. */
    public int openDocument(String tree, String document) {
        try {
            Uri uri = DocumentsContract.buildDocumentUriUsingTree(Uri.parse(tree), document);
            ParcelFileDescriptor file = getContentResolver().openFileDescriptor(uri, "r");
            return file == null ? -1 : file.detachFd();
        } catch (Exception e) {
            return -1;
        }
    }

    /** The name that the system shows for a tree, or null. */
    public String folderName(String tree) {
        try {
            Uri treeUri = Uri.parse(tree);
            Uri top = DocumentsContract.buildDocumentUriUsingTree(
                    treeUri, DocumentsContract.getTreeDocumentId(treeUri));
            return name(top);
        } catch (Exception e) {
            return null;
        }
    }

    /** Gives a tree's grant back. */
    public void releaseFolder(String tree) {
        try {
            getContentResolver().releasePersistableUriPermission(
                    Uri.parse(tree), Intent.FLAG_GRANT_READ_URI_PERMISSION);
        } catch (Exception e) {
            // It was not held.
        }
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        if (request == SCAN) {
            String text = result == RESULT_OK && data != null ? data.getStringExtra("text") : null;
            scanned = text == null ? "" : text;
            return;
        }
        if (request == PICK_FOLDER) {
            Uri uri = data == null ? null : data.getData();
            if (result == RESULT_OK && uri != null) {
                try {
                    getContentResolver().takePersistableUriPermission(
                            uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
                } catch (Exception e) {
                    // It can be read until the app ends.
                }
                pickedFolder = uri.toString();
            } else {
                pickedFolder = "";
            }
            return;
        }
        if (request != PICK) {
            super.onActivityResult(request, result, data);
            return;
        }
        Uri uri = data == null ? null : data.getData();
        if (result == RESULT_OK && uri != null) {
            pickedUri = uri;
            picked = name(uri);
        } else {
            picked = "";
        }
    }

    /** The name that the file is shown with. */
    private String name(Uri uri) {
        try (Cursor cursor = getContentResolver().query(
                uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) {
                return cursor.getString(0);
            }
        } catch (Exception e) {
            // The name is only for showing.
        }
        String last = uri.getLastPathSegment();
        return last == null ? "game" : last;
    }
}
