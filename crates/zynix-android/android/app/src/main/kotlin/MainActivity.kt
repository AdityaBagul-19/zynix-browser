package com.aditya.zynix

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.util.Log
import android.webkit.*;
import android.widget.*
import android.widget.Toast.*
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import com.aditya.zynix.databinding.ActivityMainBinding
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

class MainActivity : AppCompatActivity() {

    private lateinit var binding: ActivityMainBinding
    private lateinit var webView: WebView
    private lateinit var zynixEngine: ZynixMobileEngine
    private lateinit var permissionLauncher: ActivityResultLauncher<String[]>
    private lateinit var downloadLauncher: ActivityResultLauncher<Intent>

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        binding = ActivityMainBinding.inflate(layoutInflater)
        setContentView(binding.root)

        // Initialize permissions
        permissionLauncher = registerForActivityResult(
            ActivityResultContracts.RequestMultiplePermissions()
        ) { permissions ->
            // Handle permissions
        }

        // Initialize Zynix core engine
        zynixEngine = ZynixMobileEngine.new(android.os.Environment.getExternalPublicDirs(android.os.Environment.DIRECTORY_DOWNLOADS)[0].absolutePath)

        // Setup WebView
        webView = binding.webView
        setupWebViewClient()
        setupChromeClient()
        setupDownloadHandler()
        setupPermissionRequests()

        // Load the New Tab page
        webView.loadUrl("file:///android_asset/newtab.html")

        // Handle download completion
        downloadLauncher = registerForActivityResult(
            ActivityResultContracts.StartActivityForResult
        ) { result ->
            // Handle download result
        }
    }

    private fun setupWebViewClient() {
        webView.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView?, request: WebViewRequest?): Boolean {
                val url = request?.url ?: return false
                // Let Zynix core handle the URL
                zynixEngine.open_url(url, PrivacyMode.Normal)
                return true
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                super.onPageFinished(view, url)
                // Update UI, favicon, etc.
            }
        }
    }

    private fun setupChromeClient() {
        webView.webChromeClient = object : WebChromeClient() {
            override fun onProgressChanged(view: WebView?, newProgress: Int) {
                // Update progress bar
            }

            override fun onReceivedTitle(view: WebView?, title: String?) {
                super.onReceivedTitle(view, title)
                // Update toolbar title
            }

            override fun onPermissionRequest(permissionRequest: PermissionRequest?) {
                // Deny by default for camera/mic/geo/notifications
                permissionRequest?.deny()
            }

            override fun onDownloadStart(
                url: String,
                userAgent: String,
                contentDisposition: String,
                mimetype: String,
                contentLength: Long
            ) {
                // Let Zynix core handle the download
                zynixEngine.download_file(url, DownloadSource.Direct, PrivacyMode.Normal)
            }
        }
    }

    private fun setupDownloadHandler() {
        // Handle system download manager intents
        downloadLauncher = registerForActivityResult(
            ActivityResultContracts.StartActivityForResult()
        ) { result ->
            // Process download result
        }
    }

    private fun setupPermissionRequests() {
        // Request runtime permissions as needed
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA)
            != PackageManager.PERMISSION_GRANTED) {
            ActivityCompat.requestPermissions(this,
                arrayOf(Manifest.permission.CAMERA, Manifest.permission.MICROPHONE),
                1)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        // Handle permission results
    }
}