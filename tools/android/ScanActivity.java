// Reads a QR code with the camera, for an app that asks for one (ForgeActivity.scanCode()). What the
// camera sees is only looked at here: no picture is kept. tools/android-apk.sh has it in the APK
// with ANDROID_SCAN=1. MPL-2.0, as forge is.
package org.emuforge.app;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Insets;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.text.InputType;
import android.view.Gravity;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.IOException;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;

public class ScanActivity extends Activity implements SurfaceHolder.Callback {
    /** What a camera gives for both the screen and the code. */
    private static final int WIDTH = 1920;
    private static final int HEIGHT = 1080;

    private FrameLayout screen;
    private SurfaceView preview;
    private TextView hint;
    private HandlerThread thread;
    private Handler handler;
    private CameraDevice camera;
    private ImageReader reader;
    private int sensor = 90;
    private boolean shown;
    private boolean started;
    private boolean answered;

    /** The text of a QR code in a picture's brightness, or null. It is in forge-app (scan.rs). */
    private static native String decode(ByteBuffer pixels, int width, int height, int stride);

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        System.loadLibrary(getIntent().getStringExtra("library"));
        int edge = dp(20);
        screen = new FrameLayout(this);
        screen.setBackgroundColor(Color.BLACK);
        preview = new SurfaceView(this);
        preview.getHolder().setFixedSize(WIDTH, HEIGHT);
        preview.getHolder().addCallback(this);
        screen.addView(preview, new FrameLayout.LayoutParams(1, 1, Gravity.CENTER));
        screen.addOnLayoutChangeListener((view, l, t, r, b, ol, ot, or, ob) -> fit(r - l, b - t));

        hint = new TextView(this);
        hint.setText(getIntent().getStringExtra("hint"));
        hint.setTextColor(Color.WHITE);
        hint.setTextSize(17);
        hint.setGravity(Gravity.CENTER);
        hint.setPadding(edge, edge, edge, edge);
        hint.setBackgroundColor(0x99000000);
        LinearLayout buttons = new LinearLayout(this);
        buttons.setBackgroundColor(0x99000000);
        buttons.setPadding(edge, edge / 2, edge, edge / 2);
        buttons.addView(button("Cancel", view -> finish()));
        buttons.addView(button("From Image", view -> pickImage()));
        buttons.addView(button("Paste", view -> answer(clipboard())));
        buttons.addView(button("Type", view -> type()));
        FrameLayout over = new FrameLayout(this);
        over.addView(hint, new FrameLayout.LayoutParams(-1, -2, Gravity.TOP));
        over.addView(buttons, new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
        over.setOnApplyWindowInsetsListener((view, insets) -> {
            Insets bars = insets.getInsets(
                    WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            return insets;
        });
        screen.addView(over, new FrameLayout.LayoutParams(-1, -1));
        setContentView(screen);
        if (!allowed()) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, 1);
        }
    }

    private Button button(String text, View.OnClickListener pressed) {
        Button button = new Button(this);
        button.setText(text);
        button.setAllCaps(false);
        button.setOnClickListener(pressed);
        button.setLayoutParams(new LinearLayout.LayoutParams(0, -2, 1));
        return button;
    }

    private int dp(int size) {
        return Math.round(size * getResources().getDisplayMetrics().density);
    }

    private boolean allowed() {
        return checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] names, int[] results) {
        if (allowed()) {
            start();
        } else {
            hint.setText("The camera is not allowed. Copy the key on the server and paste it here, or type it.");
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        started = true;
        thread = new HandlerThread("scan");
        thread.start();
        handler = new Handler(thread.getLooper());
        start();
    }

    @Override
    protected void onPause() {
        started = false;
        stop();
        thread.quitSafely();
        super.onPause();
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {}

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        shown = width == WIDTH && height == HEIGHT;
        start();
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        shown = false;
        stop();
    }

    /** Makes the picture fill the screen, in its own shape. */
    private void fit(int width, int height) {
        int turned = getDisplay() == null ? 0 : getDisplay().getRotation() * 90;
        boolean upright = (sensor + turned) % 180 != 0;
        float across = upright ? HEIGHT : WIDTH;
        float down = upright ? WIDTH : HEIGHT;
        float scale = Math.max(width / across, height / down);
        FrameLayout.LayoutParams size = (FrameLayout.LayoutParams) preview.getLayoutParams();
        int w = Math.round(across * scale);
        int h = Math.round(down * scale);
        if (size.width != w || size.height != h) {
            size.width = w;
            size.height = h;
            preview.post(() -> preview.setLayoutParams(size));
        }
    }

    private void start() {
        if (!started || !shown || camera != null || reader != null || !allowed()) {
            return;
        }
        CameraManager cameras = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
        try {
            String chosen = null;
            for (String id : cameras.getCameraIdList()) {
                CameraCharacteristics of = cameras.getCameraCharacteristics(id);
                Integer facing = of.get(CameraCharacteristics.LENS_FACING);
                boolean back = facing != null && facing == CameraCharacteristics.LENS_FACING_BACK;
                if (chosen == null || back) {
                    chosen = id;
                    Integer turned = of.get(CameraCharacteristics.SENSOR_ORIENTATION);
                    sensor = turned == null ? 90 : turned;
                }
                if (back) {
                    break;
                }
            }
            if (chosen == null) {
                failed();
                return;
            }
            fit(screen.getWidth(), screen.getHeight());
            reader = ImageReader.newInstance(WIDTH, HEIGHT, ImageFormat.YUV_420_888, 2);
            reader.setOnImageAvailableListener(this::look, handler);
            cameras.openCamera(chosen, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice opened) {
                    runOnUiThread(() -> {
                        if (started && shown && reader != null) {
                            camera = opened;
                            show();
                        } else {
                            opened.close();
                        }
                    });
                }

                @Override
                public void onDisconnected(CameraDevice gone) {
                    gone.close();
                }

                @Override
                public void onError(CameraDevice gone, int why) {
                    gone.close();
                    runOnUiThread(ScanActivity.this::failed);
                }
            }, handler);
        } catch (Exception e) {
            failed();
        }
    }

    private void show() {
        try {
            Surface seen = preview.getHolder().getSurface();
            CaptureRequest.Builder request =
                    camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(seen);
            request.addTarget(reader.getSurface());
            request.set(CaptureRequest.CONTROL_AF_MODE,
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
            camera.createCaptureSession(Arrays.asList(seen, reader.getSurface()),
                    new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession session) {
                    try {
                        session.setRepeatingRequest(request.build(), null, handler);
                    } catch (Exception e) {
                        // It was closed meanwhile.
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession session) {
                    runOnUiThread(ScanActivity.this::failed);
                }
            }, handler);
        } catch (Exception e) {
            failed();
        }
    }

    private void look(ImageReader from) {
        try (Image image = from.acquireLatestImage()) {
            if (image == null) {
                return;
            }
            Image.Plane brightness = image.getPlanes()[0];
            String text = decode(brightness.getBuffer(), image.getWidth(), image.getHeight(),
                    brightness.getRowStride());
            if (text != null) {
                runOnUiThread(() -> answer(text));
            }
        } catch (IllegalStateException e) {
            // It was closed meanwhile.
        }
    }

    private void pickImage() {
        Intent intent = new Intent(Intent.ACTION_GET_CONTENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("image/*");
        try {
            startActivityForResult(intent, 2);
        } catch (Exception e) {
            hint.setText("There is no app to choose a picture with.");
        }
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        if (request != 2 || result != RESULT_OK || data == null || data.getData() == null) {
            return;
        }
        Uri image = data.getData();
        new Thread(() -> {
            String text = null;
            try {
                text = read(image);
            } catch (Exception | OutOfMemoryError e) {
                // It is no picture that can be read.
            }
            String found = text;
            runOnUiThread(() -> {
                if (found != null) {
                    answer(found);
                } else {
                    hint.setText("There is no QR code in that picture that can be read.");
                }
            });
        }).start();
    }

    /** The code of a picture that somebody sent. */
    private String read(Uri image) throws IOException {
        BitmapFactory.Options how = new BitmapFactory.Options();
        how.inJustDecodeBounds = true;
        try (InputStream in = getContentResolver().openInputStream(image)) {
            BitmapFactory.decodeStream(in, null, how);
        }
        how.inJustDecodeBounds = false;
        how.inSampleSize = 1;
        while (Math.max(how.outWidth, how.outHeight) / how.inSampleSize > 3200) {
            how.inSampleSize *= 2;
        }
        Bitmap picture;
        try (InputStream in = getContentResolver().openInputStream(image)) {
            picture = BitmapFactory.decodeStream(in, null, how);
        }
        if (picture == null) {
            return null;
        }
        int width = picture.getWidth();
        int height = picture.getHeight();
        ByteBuffer pixels = ByteBuffer.allocateDirect(width * height);
        int[] row = new int[width];
        for (int y = 0; y < height; y++) {
            picture.getPixels(row, 0, width, 0, y, width, 1);
            for (int at : row) {
                int light = (Color.red(at) * 77 + Color.green(at) * 150 + Color.blue(at) * 29) >> 8;
                // What is seen through is on white.
                int seen = Color.alpha(at);
                pixels.put((byte) ((light * seen + 255 * (255 - seen)) / 255));
            }
        }
        // Each time it is turned a little further, as the camera's pictures are.
        String text = null;
        for (int i = 0; i < 4 && text == null; i++) {
            text = decode(pixels, width, height, width);
        }
        return text;
    }

    private void failed() {
        hint.setText("The camera does not start. Copy the key on the server, and paste it here.");
    }

    private String clipboard() {
        ClipboardManager clips = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        ClipData clip = clips == null ? null : clips.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) {
            return "";
        }
        CharSequence text = clip.getItemAt(0).coerceToText(this);
        return text == null ? "" : text.toString();
    }

    /** Asks for the text itself, for a key that is only on another screen. */
    private void type() {
        EditText field = new EditText(this);
        field.setSingleLine(true);
        field.setHint("key@address");
        field.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        AlertDialog asked = new AlertDialog.Builder(this)
                .setTitle("Pairing key")
                .setView(field)
                .setNegativeButton("Cancel", null)
                .setPositiveButton("Pair", (dialog, which) -> answer(field.getText().toString()))
                .create();
        asked.getWindow().setSoftInputMode(
                WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE);
        asked.show();
        field.requestFocus();
    }

    private void answer(String text) {
        if (answered) {
            return;
        }
        if (text.trim().isEmpty()) {
            hint.setText("There is no text.");
            return;
        }
        answered = true;
        setResult(RESULT_OK, new Intent().putExtra("text", text));
        finish();
    }

    private void stop() {
        if (camera != null) {
            camera.close();
            camera = null;
        }
        if (reader != null) {
            ImageReader old = reader;
            reader = null;
            // After the picture that is looked at now.
            handler.post(old::close);
        }
    }
}
