package com.dropbridge.app

/** JNI boundary to the shared Rust core. Implementations live in the Rust
 * cdylib built from crates/mobile with --features android-jni. */
object BridgeJni {
    init { System.loadLibrary("dropbridge_mobile") }

    /** Returns JSON with managementUrl/token or {"error": ...}. */
    external fun startDaemon(dataDir: String): String
    external fun stopDaemon()
    /** Returns the actual loopback URL including token. */
    external fun managementUrl(): String
    /** Registers platform-granted content URIs; returns number of sources. */
    external fun enqueueUris(uris: Array<String>): Int

    /** Bounded native staging: begin -> append -> finish. */
    external fun stageBegin(name: String, size: Long): String
    external fun stageAppend(id: String, chunk: ByteArray): String
    external fun stageFinish(id: String): String
    external fun stageAbort(id: String): String
}
