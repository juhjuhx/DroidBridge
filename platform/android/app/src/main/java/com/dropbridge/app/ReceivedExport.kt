package com.dropbridge.app

import android.content.Context
import android.net.Uri
import android.os.CancellationSignal
import android.provider.DocumentsContract
import android.system.Os
import android.system.OsConstants
import android.system.StructStat
import java.io.File
import android.os.ParcelFileDescriptor
import java.io.IOException
import java.security.MessageDigest

internal class ReceivedExport(private val context: Context) {
    data class Item(val id: String, val name: String, val size: Long)
    private val root = File(context.filesDir, "received")
    private val receipts = context.getSharedPreferences("safExports", Context.MODE_PRIVATE)
    private val internalNames = setOf("dropbridge-settings.json", "consent-history.jsonl", "consent-history.lock")
    private fun item(name: String, stat: StructStat): Item {
        val key = "${stat.st_dev}/${stat.st_ino}/${stat.st_size}/${stat.st_mtime}/$name"
        val id = android.util.Base64.encodeToString(MessageDigest.getInstance("SHA-256").digest(key.toByteArray()),
            android.util.Base64.URL_SAFE or android.util.Base64.NO_WRAP or android.util.Base64.NO_PADDING)
        return Item(id, name, stat.st_size)
    }

    fun list(): List<Item> {
        val files = root.listFiles() ?: throw IOException("無法列出接收目錄")
        return files.mapNotNull { file ->
            if (file.name.startsWith(".") || file.name in internalNames) return@mapNotNull null
            val stat = Os.lstat(file.path)
            if (OsConstants.S_ISREG(stat.st_mode)) item(file.name, stat) else null
        }.sortedBy { it.name }
    }

    fun shareUris(selected: List<Item>): ArrayList<Uri> {
        val current = list().associateBy { it.id }
        return ArrayList(selected.map { item ->
            require(current[item.id] == item) { "原始收件已變更" }
            androidx.core.content.FileProvider.getUriForFile(context, context.packageName + ".received", File(root, item.name))
        })
    }

    fun exported(id: String) = receipts.contains(id)

    fun write(ids: List<String>, destination: Uri, tree: Boolean, signal: CancellationSignal): Int {
        require(destination.scheme == "content")
        val catalog = list().associateBy { it.id }
        val parent = if (tree) DocumentsContract.buildDocumentUriUsingTree(destination,
            DocumentsContract.getTreeDocumentId(destination)) else null
        val resolver = context.contentResolver
        var done = 0
        for (id in ids) {
            var created: Uri? = null
            try {
                signal.throwIfCanceled()
                val selected = catalog[id] ?: throw IOException("原始收件已變更")
                val source = ParcelFileDescriptor.open(File(root, selected.name), ParcelFileDescriptor.MODE_READ_ONLY)
                ParcelFileDescriptor.AutoCloseInputStream(source).use { input ->
                    val stat = Os.fstat(source.fileDescriptor)
                    require(OsConstants.S_ISREG(stat.st_mode) && item(selected.name, stat) == selected) { "原始收件已變更" }
                    val uri = if (parent != null) DocumentsContract.createDocument(resolver, parent,
                        "application/octet-stream", selected.name)?.also { created = it }
                        ?: throw IOException("無法建立目的文件") else destination
                    val descriptor = resolver.openFileDescriptor(uri, "wt", signal)
                        ?: throw IOException("無法開啟目的文件")
                    val output = ParcelFileDescriptor.AutoCloseOutputStream(descriptor)
                    signal.setOnCancelListener {
                        try { descriptor.closeWithError("匯出已取消") }
                        catch (e: IOException) { android.util.Log.w("DropBridge", "關閉匯出目的文件失敗", e) }
                    }
                    try { ExportStream.write(input, output, selected.size, signal::throwIfCanceled) }
                    finally { signal.setOnCancelListener(null) }
                }
                receipts.edit().putBoolean(id, true).apply()
                done++
            } catch (error: Exception) {
                val removed = created?.let {
                    try { DocumentsContract.deleteDocument(resolver, it) }
                    catch (cleanup: Exception) { error.addSuppressed(cleanup); false }
                }
                val reason = if (signal.isCanceled) "已取消" else error.localizedMessage ?: "供應程式寫入失敗"
                val partial = when {
                    removed == true -> "已清除未完成文件"
                    removed == false || !tree -> "請在目的地確認是否留下未完成文件"
                    else -> "尚未建立目的文件"
                }
                throw IOException("已匯出 $done/${ids.size}。$reason。$partial", error)
            }
        }
        return done
    }
}
