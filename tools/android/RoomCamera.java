// The phone's camera for a room, as small pictures for the app's library (room_camera.rs), which
// turns and encodes them. Nothing is shown or kept here. tools/android-apk.sh has it in the APK with
// ANDROID_ROOM=1. MPL-2.0, as forge is.
package org.emuforge.app;

import android.app.Activity;
import android.content.Context;
import android.graphics.ImageFormat;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Range;
import android.util.Size;
import android.view.Display;
import android.view.OrientationEventListener;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

final class RoomCamera {
    /** The least that is asked for, and how many pictures a second. */
    private static final int WIDTH = 320;
    private static final int HEIGHT = 240;
    private static final int RATE = 15;
    /** How long a camera may take to start, in seconds. */
    private static final int PATIENCE = 8;
    private static final String SEPARATOR = "\u001f";

    /** A picture: its brightness and colours, and how far it is turned clockwise to stand upright. */
    private static native void picture(long key, ByteBuffer y, ByteBuffer u, ByteBuffer v,
            int yStride, int uvStride, int uvStep, int width, int height, int turn);

    /** The system took the camera away. */
    private static native void gone(long key);

    private final long key;
    private final HandlerThread thread = new HandlerThread("room-camera");
    private final CountDownLatch started = new CountDownLatch(1);
    private final OrientationEventListener held;
    private Handler handler;
    private CameraDevice camera;
    private ImageReader reader;
    private boolean front;
    private int sensor;
    /** Why it did not start. */
    private volatile String failed;
    private volatile boolean closed;
    /** How far the phone is turned clockwise from how it is meant to be held. */
    private volatile int turned;

    private RoomCamera(Activity activity, long key) {
        this.key = key;
        Display display = activity.getDisplay();
        turned = display == null ? 0 : (360 - display.getRotation() * 90) % 360;
        // The screen may be locked upright, and the phone not.
        held = new OrientationEventListener(activity) {
            @Override
            public void onOrientationChanged(int now) {
                if (now == ORIENTATION_UNKNOWN) {
                    return;
                }
                int apart = Math.abs(now - turned);
                if (Math.min(apart, 360 - apart) > 55) {
                    turned = (now + 45) / 90 * 90 % 360;
                }
            }
        };
    }

    /** The cameras, those that look at the player first: each its id and its name. */
    static String[] list(Activity activity) {
        ArrayList<String> front = new ArrayList<>();
        ArrayList<String> rest = new ArrayList<>();
        try {
            CameraManager cameras =
                    (CameraManager) activity.getSystemService(Context.CAMERA_SERVICE);
            int back = 0;
            int others = 0;
            for (String id : cameras.getCameraIdList()) {
                CameraCharacteristics of = cameras.getCameraCharacteristics(id);
                Integer facing = of.get(CameraCharacteristics.LENS_FACING);
                if (facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT) {
                    front.add(id + SEPARATOR + named("Front camera", front.size()));
                } else if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) {
                    rest.add(id + SEPARATOR + named("Back camera", back++));
                } else {
                    rest.add(id + SEPARATOR + named("Camera", others++));
                }
            }
        } catch (Exception e) {
            // Those that were read are there.
        }
        front.addAll(rest);
        return front.toArray(new String[0]);
    }

    private static String named(String name, int before) {
        return before == 0 ? name : name + " " + (before + 1);
    }

    /** Opens a camera, and waits until it runs or does not: not on the main thread. */
    static RoomCamera open(Activity activity, String library, String id, long key) throws Exception {
        System.loadLibrary(library);
        RoomCamera camera = new RoomCamera(activity, key);
        try {
            camera.start(activity, id);
            if (!camera.started.await(PATIENCE, TimeUnit.SECONDS)) {
                camera.failed = "it did not start";
            }
        } catch (Exception e) {
            camera.failed = e.toString();
        }
        if (camera.failed != null) {
            camera.close();
        }
        return camera;
    }

    /** Why it does not run, or null. */
    String failed() {
        return failed;
    }

    /** Whether the player is on the side that it looks at. */
    boolean isFront() {
        return front;
    }

    private void start(Activity activity, String id) throws Exception {
        CameraManager cameras = (CameraManager) activity.getSystemService(Context.CAMERA_SERVICE);
        CameraCharacteristics of = cameras.getCameraCharacteristics(id);
        Integer facing = of.get(CameraCharacteristics.LENS_FACING);
        front = facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT;
        Integer angle = of.get(CameraCharacteristics.SENSOR_ORIENTATION);
        sensor = angle == null ? 0 : angle;
        Size size = size(of.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                .getOutputSizes(ImageFormat.YUV_420_888));
        Range<Integer> rate =
                rate(of.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES));
        held.enable();
        thread.start();
        handler = new Handler(thread.getLooper());
        reader = ImageReader.newInstance(size.getWidth(), size.getHeight(), ImageFormat.YUV_420_888, 2);
        reader.setOnImageAvailableListener(this::look, handler);
        cameras.openCamera(id, new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice opened) {
                camera = opened;
                if (closed) {
                    opened.close();
                    return;
                }
                run(rate);
            }

            @Override
            public void onDisconnected(CameraDevice lost) {
                stopped("another app has it");
            }

            @Override
            public void onError(CameraDevice lost, int why) {
                stopped(why == ERROR_CAMERA_IN_USE || why == ERROR_MAX_CAMERAS_IN_USE
                        ? "another app has it" : "the system's error " + why);
            }
        }, handler);
    }

    /** The smallest size that is enough, of the sensor's own shape where there is one. */
    private static Size size(Size[] all) {
        Size best = null;
        for (Size size : all) {
            if (size.getWidth() < WIDTH || size.getHeight() < HEIGHT) {
                continue;
            }
            if (best == null || cost(size) < cost(best)) {
                best = size;
            }
        }
        return best == null ? all[0] : best;
    }

    private static long cost(Size size) {
        boolean shape = size.getWidth() * 3 == size.getHeight() * 4;
        return (long) size.getWidth() * size.getHeight() * (shape ? 1 : 4);
    }

    /** The slowest rate that is enough; the light decides where it can be slower still. */
    private static Range<Integer> rate(Range<Integer>[] all) {
        Range<Integer> best = null;
        for (Range<Integer> range : Arrays.asList(all)) {
            if (range.getUpper() < RATE) {
                continue;
            }
            if (best == null || range.getUpper() < best.getUpper()
                    || (range.getUpper().equals(best.getUpper()) && range.getLower() < best.getLower())) {
                best = range;
            }
        }
        return best;
    }

    private void run(Range<Integer> rate) {
        try {
            CaptureRequest.Builder request =
                    camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(reader.getSurface());
            if (rate != null) {
                request.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, rate);
            }
            camera.createCaptureSession(Collections.singletonList(reader.getSurface()),
                    new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession session) {
                    try {
                        session.setRepeatingRequest(request.build(), null, handler);
                        started.countDown();
                    } catch (Exception e) {
                        stopped(e.toString());
                    }
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession session) {
                    stopped("the system did not set it up");
                }
            }, handler);
        } catch (Exception e) {
            stopped(e.toString());
        }
    }

    private void stopped(String why) {
        if (started.getCount() > 0) {
            failed = why;
            started.countDown();
        } else if (!closed) {
            gone(key);
        }
    }

    private void look(ImageReader from) {
        try (Image image = from.acquireLatestImage()) {
            if (image == null || closed) {
                return;
            }
            int turn = (sensor + (front ? 360 - turned : turned)) % 360;
            Image.Plane[] planes = image.getPlanes();
            picture(key, planes[0].getBuffer(), planes[1].getBuffer(), planes[2].getBuffer(),
                    planes[0].getRowStride(), planes[1].getRowStride(), planes[1].getPixelStride(),
                    image.getWidth(), image.getHeight(), turn);
        } catch (IllegalStateException e) {
            // It was closed meanwhile.
        }
    }

    /** Lets the camera go, and waits for it: another may be opened next. */
    void close() {
        closed = true;
        held.disable();
        if (handler == null) {
            return;
        }
        // After the picture that is looked at now, and on the thread that opened it.
        CountDownLatch done = new CountDownLatch(1);
        handler.post(() -> {
            if (camera != null) {
                camera.close();
            }
            if (reader != null) {
                reader.close();
            }
            thread.quitSafely();
            done.countDown();
        });
        try {
            done.await(PATIENCE, TimeUnit.SECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }
}
