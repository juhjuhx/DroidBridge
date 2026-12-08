package com.dropbridge.app

import java.io.BufferedOutputStream
import java.io.IOException
import java.io.OutputStream
import org.json.JSONObject

private fun checkedStageResult(raw: String): JSONObject = JSONObject(raw).also {
    if (it.has("error")) throw IOException(it.getString("error"))
}

internal fun stageSource(name: String, size: Long, beforeFinish: () -> Unit = {}, write: (OutputStream) -> Unit) {
    val id = checkedStageResult(BridgeJni.stageBegin(name, size)).getString("id")
    try {
        val sink = object : OutputStream() {
            override fun write(value: Int) = write(byteArrayOf(value.toByte()), 0, 1)
            override fun write(bytes: ByteArray, offset: Int, length: Int) {
                if (length == 0) return
                val chunk = if (offset == 0 && length == bytes.size) bytes else bytes.copyOfRange(offset, offset + length)
                checkedStageResult(BridgeJni.stageAppend(id, chunk))
            }
        }
        val buffered = BufferedOutputStream(sink, 64 * 1024)
        write(buffered)
        buffered.flush()
        beforeFinish()
        checkedStageResult(BridgeJni.stageFinish(id)).getString("sourceId")
    } catch (error: Throwable) {
        try { BridgeJni.stageAbort(id) } catch (abort: Exception) { error.addSuppressed(abort) }
        throw error
    }
}
