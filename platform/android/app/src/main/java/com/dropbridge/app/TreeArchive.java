package com.dropbridge.app;

import java.io.IOException;
import java.io.OutputStream;
import java.util.ArrayDeque;
import java.util.HashSet;
import java.util.zip.Deflater;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;

/** Writes a granted tree in one pass, including explicit entries for empty directories. */
final class TreeArchive {
    static final class Document {
        final String id, name, mime;
        final boolean directory;
        Document(String id, String name, String mime, boolean directory) {
            this.id = id;
            this.name = name;
            this.mime = mime;
            this.directory = directory;
        }
    }

    interface Provider {
        Iterable<Document> children(String id) throws IOException;
        void copy(String id, OutputStream output) throws IOException;
        void checkCancelled();
    }

    private static final class Directory {
        final String id, prefix;
        Directory(String id, String prefix) { this.id = id; this.prefix = prefix; }
    }

    static String segment(String name) throws IOException {
        if (name == null || name.isEmpty() || name.equals(".") || name.equals("..")
                || name.indexOf('/') >= 0 || name.indexOf(92) >= 0 || name.indexOf(0) >= 0)
            throw new IOException("無法封裝資料夾項目名稱：" + name);
        return name;
    }

    static void write(String root, Provider provider, OutputStream destination) throws IOException {
        ArrayDeque<Directory> pending = new ArrayDeque<>();
        HashSet<String> visited = new HashSet<>();
        pending.push(new Directory(root, ""));
        try (ZipOutputStream zip = new ZipOutputStream(destination)) {
            while (!pending.isEmpty()) {
                provider.checkCancelled();
                Directory dir = pending.pop();
                if (!visited.add(dir.id)) throw new IOException("供應程式重複列出資料夾：" + dir.prefix);
                HashSet<String> names = new HashSet<>();
                for (Document doc : provider.children(dir.id)) {
                    provider.checkCancelled();
                    String name = segment(doc.name);
                    if (!names.add(name)) throw new IOException("資料夾內有同名項目：" + name);
                    String path = dir.prefix + name;
                    if (doc.directory) path += "/";
                    boolean media = doc.mime.startsWith("video/") || doc.mime.startsWith("audio/")
                            || doc.mime.startsWith("image/") || doc.mime.equals("application/zip");
                    // Level zero supports a ZIP data descriptor without prereading size or CRC.
                    zip.setLevel(media ? Deflater.NO_COMPRESSION : Deflater.BEST_SPEED);
                    zip.putNextEntry(new ZipEntry(path));
                    if (doc.directory) pending.push(new Directory(doc.id, path));
                    else provider.copy(doc.id, zip);
                    zip.closeEntry();
                }
            }
            provider.checkCancelled();
        }
    }
}
