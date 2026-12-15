package com.dropbridge.app

import android.content.Intent
import android.content.ContentResolver
import android.content.ActivityNotFoundException
import android.app.NotificationManager
import android.os.Build
import android.provider.Settings
import androidx.activity.result.contract.ActivityResultContracts
import android.net.Uri
import android.net.wifi.WifiManager
import android.util.Log
import android.os.CancellationSignal
import android.widget.Button
import android.widget.LinearLayout
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.widget.Toast
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject

class DropBridgeActivity : AppCompatActivity() {
    private lateinit var web: WebView
    private var currentEndpoint: String? = null
    private var pendingIncoming: Intent? = null
    private var fileCallback: ValueCallback<Array<Uri>>? = null

    private lateinit var folderButton: Button
    private var folderImport: CancellationSignal? = null

    private lateinit var exportButton: Button
    private val exporter by lazy { ReceivedExport(applicationContext) }
    private var selectedExports = arrayListOf<String>()
    private var exportSignal: CancellationSignal? = null

    private val pickShareFiles = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) openShareSheet("分享檔案") { uris }
    }

    private fun selectReceived() {
        lifecycleScope.launch {
            val items = try { kotlinx.coroutines.withContext(Dispatchers.IO) { exporter.list() } }
                catch (e: Exception) { Toast.makeText(this@DropBridgeActivity, e.message, Toast.LENGTH_LONG).show(); return@launch }
            if (items.isEmpty()) {
                Toast.makeText(this@DropBridgeActivity, "尚無可匯出的收件", Toast.LENGTH_SHORT).show()
                return@launch
            }
            val checked = BooleanArray(items.size)
            val labels = items.map { if (exporter.exported(it.id)) "${it.name}（已匯出）" else it.name }.toTypedArray()
            androidx.appcompat.app.AlertDialog.Builder(this@DropBridgeActivity).setTitle("匯出已接收檔案")
                .setMultiChoiceItems(labels, checked) { _, i, value -> checked[i] = value }
                .setNegativeButton("取消", null)
                .setNeutralButton("系統分享") { _, _ ->
                    val chosen = items.filterIndexed { i, _ -> checked[i] }
                    if (chosen.isNotEmpty()) shareReceived(chosen)
                }
                .setPositiveButton("選擇目的地") { _, _ ->
                    val chosen = items.filterIndexed { i, _ -> checked[i] }
                    if (chosen.isNotEmpty()) {
                        selectedExports = ArrayList(chosen.map { it.id })
                        val picker = if (chosen.size == 1) Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                            addCategory(Intent.CATEGORY_OPENABLE)
                            type = "application/octet-stream"
                            putExtra(Intent.EXTRA_TITLE, chosen.single().name)
                        } else Intent(Intent.ACTION_OPEN_DOCUMENT_TREE)
                        startActivityForResult(picker, REQUEST_EXPORT)
                    }
                }.show()
        }
    }

    private fun shareReceived(items: List<ReceivedExport.Item>) {
        openShareSheet("分享已接收檔案") { exporter.shareUris(items) }
    }

    private fun openShareSheet(title: String, selected: () -> List<Uri>) {
        lifecycleScope.launch {
            try {
                val share = withContext(Dispatchers.IO) {
                    val uris = selected()
                    require(uris.isNotEmpty() && uris.all { it.scheme == ContentResolver.SCHEME_CONTENT }) {
                        "系統分享需要可存取的文件內容"
                    }
                    val intent = if (uris.size == 1) Intent(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris.single())
                        else Intent(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
                    val types = uris.map { contentResolver.getType(it) ?: "application/octet-stream" }.distinct()
                    intent.type = types.singleOrNull() ?: "*/*"
                    intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    intent.clipData = android.content.ClipData.newRawUri("DropBridge", uris.first()).apply {
                        uris.drop(1).forEach { addItem(android.content.ClipData.Item(it)) }
                    }
                    intent
                }
                startActivity(Intent.createChooser(share, title))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Toast.makeText(this@DropBridgeActivity, e.localizedMessage ?: "無法開啟分享", Toast.LENGTH_LONG).show()
            }
        }
    }

    override fun onSaveInstanceState(state: Bundle) {
        state.putStringArrayList("exportSelection", selectedExports)
        super.onSaveInstanceState(state)
    }

    private lateinit var notificationButton: Button
    private val requestNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        updateNotificationButton()
        if (!granted && Build.VERSION.SDK_INT >= 33 &&
            !shouldShowRequestPermissionRationale(android.Manifest.permission.POST_NOTIFICATIONS)) {
            androidx.appcompat.app.AlertDialog.Builder(this)
                .setMessage("傳輸仍可繼續。若要接收通知，可在系統設定中開啟。")
                .setNegativeButton("稍後", null)
                .setPositiveButton("通知設定") { _, _ -> openNotificationSettings() }
                .show()
        }
    }
    private fun openNotificationSettings() {
        val channel = getSystemService(NotificationManager::class.java).getNotificationChannel("transfer")
        val settings = if (channel?.importance == NotificationManager.IMPORTANCE_NONE &&
            getSystemService(NotificationManager::class.java).areNotificationsEnabled()) {
            Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_CHANNEL_ID, channel.id)
        } else Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
        startActivity(settings.putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
    }

    private fun updateNotificationButton() {
        val manager = getSystemService(NotificationManager::class.java)
        val channelEnabled = manager.getNotificationChannel("transfer")?.importance != NotificationManager.IMPORTANCE_NONE
        notificationButton.visibility = if (manager.areNotificationsEnabled() && channelEnabled)
            android.view.View.GONE else android.view.View.VISIBLE
    }
    override fun onResume() {
        super.onResume()
        updateNotificationButton()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        web = WebView(this)
        folderButton = Button(this).apply {
            text = "選取資料夾"
            isEnabled = false
            setOnClickListener {
                val active = folderImport
                if (active != null) active.cancel()
                else startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), REQUEST_TREE)
            }
        }
        selectedExports = savedInstanceState?.getStringArrayList("exportSelection") ?: arrayListOf()
        exportButton = Button(this).apply {
            text = "匯出收件"
            setOnClickListener {
                val active = exportSignal
                if (active == null) selectReceived() else active.cancel()
            }
        }
        notificationButton = Button(this).apply {
            text = "開啟傳輸通知"
            setOnClickListener {
                val permission = android.Manifest.permission.POST_NOTIFICATIONS
                if (Build.VERSION.SDK_INT >= 33 &&
                    checkSelfPermission(permission) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    requestNotifications.launch(permission)
                } else openNotificationSettings()
            }
        }
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            ViewCompat.setOnApplyWindowInsetsListener(this) { view, insets ->
                val safe = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
                view.setPadding(safe.left, safe.top, safe.right, safe.bottom)
                insets
            }
            addView(notificationButton)
            addView(LinearLayout(this@DropBridgeActivity).apply {
                addView(folderButton, LinearLayout.LayoutParams(0, -2, 1f))
                addView(exportButton, LinearLayout.LayoutParams(0, -2, 1f))
                addView(Button(this@DropBridgeActivity).apply {
                    text = "系統分享"
                    setOnClickListener { pickShareFiles.launch(arrayOf("*/*")) }
                }, LinearLayout.LayoutParams(0, -2, 1f))
            })
            addView(web, LinearLayout.LayoutParams(-1, 0, 1f))
        })
        web.settings.javaScriptEnabled = true
        web.settings.domStorageEnabled = true
        web.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val url = request.url
                val managementPort = currentEndpoint?.let { Uri.parse(it).port }
                if (url.scheme == "http" && url.host == "127.0.0.1" &&
                    url.port == managementPort && url.userInfo == null) {
                    return false
                }
                if (request.isForMainFrame && request.hasGesture() && url.host != null &&
                    (url.scheme == "http" || url.scheme == "https")) {
                    // Guest links are for a browser, while this view stays on the management page.
                    val browse = Intent(Intent.ACTION_VIEW, url).addCategory(Intent.CATEGORY_BROWSABLE)
                    try {
                        startActivity(browse)
                    } catch (_: ActivityNotFoundException) {
                        Toast.makeText(this@DropBridgeActivity, "找不到可開啟分享網址的瀏覽器", Toast.LENGTH_LONG).show()
                    }
                }
                return true
            }
        }
        web.webChromeClient = object : WebChromeClient() {
            override fun onShowFileChooser(
                view: WebView?, callback: ValueCallback<Array<Uri>>?, params: FileChooserParams?
            ): Boolean {
                fileCallback?.onReceiveValue(null)
                fileCallback = callback
                val intent = params?.createIntent() ?: Intent(Intent.ACTION_GET_CONTENT).apply {
                    type = "*/*"; putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                }
                @Suppress("DEPRECATION")
                startActivityForResult(intent, REQUEST_FILE)
                return true
            }
        }
        if (savedInstanceState == null) pendingIncoming = intent
    }

    // Only visible discovery needs unfiltered Wi-Fi multicast. The foreground
    // service keeps active transfers alive without holding this radio resource.
    private var discoveryLock: WifiManager.MulticastLock? = null

    private fun enableDiscovery() {
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        val lock = wifi.createMulticastLock("DropBridgeDiscovery")
        try {
            lock.acquire()
            discoveryLock = lock
            Log.i("DropBridgeDiscovery", "foreground multicast held=${lock.isHeld}")
        } catch (error: SecurityException) {
            Log.w("DropBridgeDiscovery", "Wi-Fi multicast unavailable", error)
            Toast.makeText(this, "無法啟用 Wi-Fi 多播探索，可使用手動連線", Toast.LENGTH_LONG).show()
        }
    }

    private fun disableDiscovery() {
        discoveryLock?.let {
            it.release()
            Log.i("DropBridgeDiscovery", "foreground multicast held=${it.isHeld}")
        }
        discoveryLock = null
    }

    override fun onStop() {
        disableDiscovery()
        super.onStop()
    }

    override fun onStart() {
        super.onStart()
        enableDiscovery()
        val started = JSONObject(BridgeJni.startDaemon(filesDir.absolutePath))
        if (started.has("error")) {
            disableDiscovery()
            web.loadData("<h2>DropBridge failed to start</h2><p>${started.getString("error")}</p>", "text/html", "utf-8")
        } else {
            folderButton.isEnabled = true
            val endpoint = started.getString("managementUrl")
            if (endpoint != currentEndpoint) {
                currentEndpoint = endpoint
                web.loadUrl(endpoint)
            }
            startForegroundService(Intent(this, TransferService::class.java))
            handleIncoming(pendingIncoming)
            pendingIncoming = null
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (BridgeJni.managementUrl().isEmpty()) pendingIncoming = intent else handleIncoming(intent)
    }

    private fun handleIncoming(intent: Intent?) {
        val uris: List<Uri> = when (intent?.action) {
            Intent.ACTION_SEND -> listOfNotNull(
                if (android.os.Build.VERSION.SDK_INT >= 33)
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                else @Suppress("DEPRECATION") intent.getParcelableExtra(Intent.EXTRA_STREAM)
            )
            Intent.ACTION_SEND_MULTIPLE -> if (android.os.Build.VERSION.SDK_INT >= 33)
                intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else @Suppress("DEPRECATION") intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
            else -> emptyList()
        }
        if (uris.isNotEmpty()) lifecycleScope.launch(Dispatchers.IO) { stageUris(uris) }
    }

    /** Copies platform-granted URIs into quota-checked staging in 64 KiB chunks. */
    private fun stageUris(uris: List<Uri>) {
        for (uri in uris) {
            val name = try {
                contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                    if (cursor.moveToFirst()) cursor.getString(0) else null
                }
            } catch (_: Exception) { null } ?: uri.lastPathSegment?.substringAfterLast('/') ?: "shared-file"
            val descriptor = try {
                requireNotNull(contentResolver.openFileDescriptor(uri, "r")) { "無法開啟 $name" }
            } catch (error: Exception) {
                runOnUiThread { Toast.makeText(this, error.localizedMessage ?: "無法讀取 $name", Toast.LENGTH_LONG).show() }
                continue
            }
            // statSize == -1 for many SAF/streaming URIs; 0 means unknown-size
            // to the Rust staging boundary and is bounded by max_file_mb.
            val size = maxOf(0L, descriptor.statSize)
            val input = ParcelFileDescriptor.AutoCloseInputStream(descriptor)
            try {
                input.use { stream -> stageSource(name, size) { sink -> stream.copyTo(sink, 64 * 1024) } }
            } catch (e: Exception) {
                runOnUiThread { Toast.makeText(this, e.message ?: "無法匯入檔案", Toast.LENGTH_LONG).show() }
            }
        }
    }

    @Deprecated("Deprecated for older SDK compatibility")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_EXPORT) {
            val ids = selectedExports.toList()
            selectedExports.clear()
            val destination = data?.data
            if (resultCode == RESULT_OK && destination != null && ids.isNotEmpty()) {
                val signal = CancellationSignal()
                exportSignal = signal
                exportButton.text = "取消匯出"
                lifecycleScope.launch(Dispatchers.IO) {
                    val result = try {
                        val count = exporter.write(ids, destination, ids.size > 1, signal)
                        "已匯出 $count 個檔案"
                    } catch (e: Exception) { e.localizedMessage ?: "匯出失敗" }
                    runOnUiThread {
                        Toast.makeText(applicationContext, result, Toast.LENGTH_LONG).show()
                        if (!isDestroyed) {
                            exportSignal = null
                            exportButton.text = "匯出收件"
                        }
                    }
                }
            }
            return
        }
        if (requestCode == REQUEST_TREE && resultCode == RESULT_OK) {
            val tree = data?.data ?: return
            val signal = CancellationSignal()
            folderImport = signal
            folderButton.text = "取消資料夾匯入"
            lifecycleScope.launch(Dispatchers.IO) {
                val message = try {
                    SafTreeImport(contentResolver, tree, signal).stage()
                    "資料夾已加入待傳檔案"
                } catch (e: Exception) {
                    if (signal.isCanceled) "已取消資料夾匯入" else e.localizedMessage ?: "資料夾匯入失敗"
                }
                runOnUiThread {
                    if (!isDestroyed && folderImport === signal) {
                        folderImport = null
                        folderButton.text = "選取資料夾"
                        Toast.makeText(this@DropBridgeActivity, message, Toast.LENGTH_LONG).show()
                    }
                }
            }
        }
        if (requestCode == REQUEST_FILE) {
            if (resultCode != RESULT_OK) {
                fileCallback?.onReceiveValue(null)
                fileCallback = null
                return
            }
            val results = mutableListOf<Uri>()
            data?.data?.let { results.add(it) }
            data?.clipData?.let { clip ->
                for (i in 0 until clip.itemCount) results.add(clip.getItemAt(i).uri)
            }
            // WebView input already stages through /api/stage. Do not stage the same URI again.
            fileCallback?.onReceiveValue(results.distinct().toTypedArray())
            fileCallback = null
        }
    }

    override fun onDestroy() {
        // The foreground service owns the runtime; rotating the activity does
        // not stop active transfers.
        fileCallback?.onReceiveValue(null)
        fileCallback = null
        exportSignal?.cancel()
        folderImport?.cancel()
        web.stopLoading()
        (web.parent as? android.view.ViewGroup)?.removeView(web)
        web.destroy()
        super.onDestroy()
    }

    companion object { private const val REQUEST_FILE = 42; private const val REQUEST_TREE = 43; private const val REQUEST_EXPORT = 44 }
}
