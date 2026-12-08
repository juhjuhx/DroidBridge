package com.dropbridge.app;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

final class ExportStream {
    /** The caller owns the source. Returning certifies that destination.close succeeded. */
    static void write(InputStream source, OutputStream destination, long expected, Runnable check)
            throws IOException {
        try (OutputStream out = destination) {
            byte[] buffer = new byte[64 * 1024];
            long total = 0;
            while (true) {
                check.run();
                int n = source.read(buffer);
                if (n == -1) break;
                if (n > expected - total) throw new IOException("原始收件長度已變更");
                out.write(buffer, 0, n);
                total += n;
            }
            if (total != expected) throw new IOException("原始收件長度已變更");
            out.flush();
            check.run();
        }
    }
}
