package com.dropbridge.app

import android.content.ContentResolver
import android.net.Uri
import android.os.CancellationSignal
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import java.io.IOException
import java.io.OutputStream

internal class SafTreeImport(
    private val resolver: ContentResolver,
    private val tree: Uri,
    private val signal: CancellationSignal
) : TreeArchive.Provider {
    private val root = DocumentsContract.getTreeDocumentId(tree)
    private fun document(id: String) = DocumentsContract.buildDocumentUriUsingTree(tree, id)
    private val buffer = ByteArray(64 * 1024)

    private fun list(uri: Uri): List<TreeArchive.Document> {
        val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE)
        return resolver.query(uri, columns, null, null, null, signal)?.use { cursor ->
            val result = mutableListOf<TreeArchive.Document>()
            while (cursor.moveToNext()) {
                checkCancelled()
                val mime = cursor.getString(2) ?: throw IOException("文件缺少 MIME 類型")
                result.add(TreeArchive.Document(cursor.getString(0) ?: throw IOException("文件缺少識別碼"),
                    TreeArchive.segment(cursor.getString(1)), mime, mime == Document.MIME_TYPE_DIR))
            }
            val extras = cursor.extras
            extras.getString(DocumentsContract.EXTRA_ERROR)?.let { throw IOException(it) }
            if (extras.getBoolean(DocumentsContract.EXTRA_LOADING)) throw IOException("資料夾仍在載入，請稍後重試")
            result
        } ?: throw IOException("無法列出資料夾")
    }

    override fun children(id: String) = list(DocumentsContract.buildChildDocumentsUriUsingTree(tree, id))
    override fun checkCancelled() = signal.throwIfCanceled()

    override fun copy(id: String, output: OutputStream) {
        val asset = resolver.openAssetFileDescriptor(document(id), "r", signal) ?: throw IOException("無法開啟文件")
        asset.use {
            val expected = it.declaredLength
            it.createInputStream().use { input ->
                signal.setOnCancelListener { input.close() }
                try {
                    var count = 0L
                    while (true) {
                        checkCancelled()
                        val read = input.read(buffer)
                        if (read < 0) break
                        output.write(buffer, 0, read)
                        count += read
                    }
                    checkCancelled()
                    it.parcelFileDescriptor.checkError()
                    if (expected >= 0 && count != expected) throw IOException("文件長度與供應程式宣告不符")
                } finally { signal.setOnCancelListener(null) }
            }
        }
    }

    fun stage() {
        val folder = list(document(root)).singleOrNull() ?: throw IOException("找不到所選資料夾")
        if (!folder.directory) throw IOException("所選項目並非資料夾")
        stageSource(folder.name + ".zip", 0, ::checkCancelled) { TreeArchive.write(root, this, it) }
    }
}
