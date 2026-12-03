// The activity of forge-app's Android apps: Android's NativeActivity, which runs the app's
// library, and what only Java can do for it. tools/android-apk.sh builds it into every APK.
// MPL-2.0, as forge is.
package org.emuforge.app;

import android.app.NativeActivity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import java.util.ArrayList;

public class ForgeActivity extends NativeActivity {
    private static final int PICK = 0x6f70;
    private static final int PICK_FOLDER = 0x6f71;

    /** What separates the parts of a document's line in listDocuments(): no name has it. */
    private static final String SEPARATOR = "\u001f";

    /** What the folder picker gave: null while it is open, "" when nothing was picked, or else
     *  the tree's address. */
    private volatile String pickedFolder = "";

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
