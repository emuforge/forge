// The activity of forge-app's Android apps: Android's NativeActivity, which runs the app's
// library, and what only Java can do for it. tools/android-apk.sh builds it into every APK.
// MPL-2.0, as forge is.
package org.emuforge.app;

import android.app.NativeActivity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

public class ForgeActivity extends NativeActivity {
    private static final int PICK = 0x6f70;

    /** What the picker gave: null while it is open, "" when nothing was picked, or else the
     *  file's name. */
    private volatile String picked = "";

    /** The file that was picked last. */
    private volatile Uri pickedUri;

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

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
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
