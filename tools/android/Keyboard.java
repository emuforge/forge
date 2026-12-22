// The system's keyboard for an app that draws its own text fields: a view of no size that takes the
// focus, and tells the app what is typed as a person at a keyboard would type it. MPL-2.0, as forge is.
package org.emuforge.app;

import android.app.Activity;
import android.content.Context;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

final class Keyboard extends View {
    /** What was typed: Backspace as \b for each character that goes, Enter as \r. */
    private static native void typed(String text);

    /** How much of the window's bottom the keyboard covers now. */
    private static native void covers(int height);

    private final InputMethodManager methods;
    /** The text as the keyboard knows it, which corrects its words in it, and what the app was told. */
    private final Editable text = Editable.Factory.getInstance().newEditable("");
    private String told = "";
    /** Whether Enter sends a line, and the keyboard stays for the next one. */
    private boolean sends;

    Keyboard(Activity activity, String library) {
        super(activity);
        System.loadLibrary(library);
        methods = (InputMethodManager) activity.getSystemService(Context.INPUT_METHOD_SERVICE);
        setFocusable(true);
        setFocusableInTouchMode(true);
        activity.addContentView(this, new ViewGroup.LayoutParams(1, 1));
    }

    void open(boolean sends) {
        this.sends = sends;
        forget();
        requestFocus();
        methods.restartInput(this);
        methods.showSoftInput(this, 0);
    }

    void close() {
        methods.hideSoftInputFromWindow(getWindowToken(), 0);
        clearFocus();
    }

    @Override
    public WindowInsets onApplyWindowInsets(WindowInsets insets) {
        covers(insets.getInsets(WindowInsets.Type.ime()).bottom);
        return super.onApplyWindowInsets(insets);
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        info.inputType = InputType.TYPE_CLASS_TEXT;
        info.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI
                | (sends ? EditorInfo.IME_ACTION_SEND : EditorInfo.IME_ACTION_DONE);
        info.initialSelStart = Selection.getSelectionStart(text);
        info.initialSelEnd = Selection.getSelectionEnd(text);
        return new Typing();
    }

    private void forget() {
        text.clear();
        Selection.setSelection(text, 0);
        told = "";
    }

    /** Tells the app how the text changed: it takes what is typed at its end. */
    private void tell() {
        String now = text.toString();
        int same = 0;
        int most = Math.min(now.length(), told.length());
        while (same < most && now.charAt(same) == told.charAt(same)) {
            same++;
        }
        if (same > 0 && Character.isHighSurrogate(told.charAt(same - 1))) {
            same--;
        }
        String said = "\b".repeat(told.codePointCount(same, told.length())) + now.substring(same);
        told = now;
        if (!said.isEmpty()) {
            typed(said);
        }
    }

    private void enter() {
        typed("\r");
        if (sends) {
            forget();
            methods.restartInput(this);
        } else {
            close();
        }
    }

    private final class Typing extends BaseInputConnection {
        /** How many edits are open: the app is told when the last one ends. */
        private int open;

        Typing() {
            super(Keyboard.this, true);
        }

        @Override
        public Editable getEditable() {
            return text;
        }

        private boolean told(boolean done) {
            if (open == 0) {
                tell();
            }
            return done;
        }

        @Override
        public boolean beginBatchEdit() {
            open++;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            open = Math.max(0, open - 1);
            told(true);
            return open > 0;
        }

        @Override
        public boolean commitText(CharSequence said, int at) {
            // Some keyboards send Enter as a new line.
            if ("\n".contentEquals(said)) {
                enter();
                return true;
            }
            return told(super.commitText(said, at));
        }

        @Override
        public boolean setComposingText(CharSequence said, int at) {
            return told(super.setComposingText(said, at));
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            // What the field had before the keyboard came is not in the text here.
            int here = Math.max(0, Selection.getSelectionStart(text));
            if (before > here) {
                typed("\b".repeat(before - here));
            }
            return told(super.deleteSurroundingText(Math.min(before, here), after));
        }

        @Override
        public boolean performEditorAction(int action) {
            enter();
            return true;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (event.getAction() != KeyEvent.ACTION_DOWN) {
                return true;
            }
            int c = event.getUnicodeChar();
            if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                deleteSurroundingText(1, 0);
            } else if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER) {
                enter();
            } else if (c != 0 && (c & Character.MAX_VALUE) == c) {
                commitText(String.valueOf((char) c), 1);
            }
            return true;
        }
    }
}
