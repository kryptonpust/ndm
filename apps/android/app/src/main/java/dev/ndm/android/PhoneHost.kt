package dev.ndm.android

import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.Uri
import android.os.BatteryManager
import android.os.Build
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.MediaStore
import android.provider.MediaStore.MediaColumns
import android.system.ErrnoException
import android.system.OsConstants
import android.util.Log
import android.webkit.MimeTypeMap
import dev.ndm.core.Conditions
import dev.ndm.core.Host
import dev.ndm.core.HostException
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException

/** What only the phone can do: its state, and the public places for finished files. */
class PhoneHost(private val context: Context) : Host {
    private val resolver = context.contentResolver

    override fun conditions(): Conditions {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        // What the rest of the phone shows.
        val battery = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        return Conditions(
            metered = if (cm.activeNetwork == null) null else cm.isActiveNetworkMetered,
            // Plugged in counts as power, also while the phone holds its charge.
            onBattery = battery?.let { it.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) == 0 },
            batteryPercent = battery?.let(::percent),
        )
    }

    /** Null when Android does not say. */
    private fun percent(battery: Intent): UByte? {
        val level = battery.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = battery.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        if (level < 0 || scale <= 0) return null
        return (level * 100 / scale).takeIf { it in 0..100 }?.toUByte()
    }

    override fun log(line: String) {
        // Errors can name the address of a download: nothing for the log of a release.
        if (BuildConfig.DEBUG) Log.i(NdmApp.TAG, line)
    }

    @Suppress("DEPRECATION") // The path is what the engine reads from; it is the app's own file.
    override fun publishedPath(uri: String): String? {
        // Android 10 does not let an app open even its own published files by path.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return null
        val u = Uri.parse(uri)
        if (!isMediaStore(u)) return null
        return try {
            query(u, MediaColumns.DATA) { it.getString(0) }?.takeIf { File(it).canRead() }
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "no path for $uri", e)
            null
        }
    }

    override fun sealKeys(plain: ByteArray): ByteArray = try {
        KeySeal.seal(plain)
    } catch (e: Exception) {
        Log.e(NdmApp.TAG, "the Keystore refused", e)
        throw HostException.Failed(e.message ?: e.javaClass.simpleName)
    }

    override fun openKeys(sealed: ByteArray): ByteArray = try {
        KeySeal.open(sealed)
    } catch (e: Exception) {
        Log.e(NdmApp.TAG, "the device keys cannot be opened", e)
        throw HostException.Failed(e.message ?: e.javaClass.simpleName)
    }

    override fun publishBegin(treeUri: String?, relativePath: String, size: ULong): String = words {
        val name = relativePath.substringAfterLast('/')
        val folder = relativePath.substringBeforeLast('/', "")
        if (treeUri != null) {
            createDocument(Uri.parse(treeUri), folder, name)
        } else {
            val values = ContentValues().apply {
                put(MediaColumns.DISPLAY_NAME, name)
                put(
                    MediaColumns.RELATIVE_PATH,
                    listOf(Environment.DIRECTORY_DOWNLOADS, folder).filter { it.isNotEmpty() }.joinToString("/"),
                )
                // Not visible to other apps before the last byte is there.
                put(MediaColumns.IS_PENDING, 1)
            }
            resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
        }?.toString() ?: throw IOException("Android did not create the file")
    }

    override fun publishCopy(path: String, uri: String, size: ULong): String = words {
        val to = Uri.parse(uri)
        val out = resolver.openFileDescriptor(to, "w") ?: throw IOException("Android did not open the file")
        out.use { fd ->
            FileInputStream(File(path)).channel.use { from ->
                FileOutputStream(fd.fileDescriptor).channel.use { ch ->
                    var at = 0L
                    val total = from.size()
                    while (at < total) {
                        val n = from.transferTo(at, minOf(total - at, 8L shl 20), ch)
                        if (n <= 0) throw IOException("the copy stopped at $at of $total bytes")
                        at += n
                    }
                    ch.force(true)
                    if (at != size.toLong()) throw IOException("the file has $at bytes instead of $size")
                }
            }
        }
        if (isMediaStore(to)) {
            resolver.update(to, ContentValues().apply { put(MediaColumns.IS_PENDING, 0) }, null, null)
        }
        displayName(to) ?: File(path).name
    }

    override fun publishFinished(uri: String, size: ULong): String? = try {
        val u = Uri.parse(uri)
        val sizeColumn = if (isMediaStore(u)) MediaColumns.SIZE else Document.COLUMN_SIZE
        // An entry that is still pending is not found by a plain query.
        val found = query(u, sizeColumn) { it.getLong(0) }
        if (found == size.toLong()) displayName(u) else null
    } catch (e: Exception) {
        Log.w(NdmApp.TAG, "cannot look at $uri", e)
        null
    }

    override fun remove(uris: List<String>): Boolean = uris.map { text ->
        val u = Uri.parse(text)
        try {
            val gone = if (isMediaStore(u)) {
                resolver.delete(u, null, null) > 0
            } else {
                DocumentsContract.deleteDocument(resolver, u)
            }
            // Deleted by someone else counts too.
            gone || query(u, null) { true } == null
        } catch (e: Exception) {
            Log.w(NdmApp.TAG, "cannot remove $text", e)
            isMissing(u, e)
        }
    }.all { it }

    override fun setTrashed(uris: List<String>, trashed: Boolean): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || uris.isEmpty()) return false
        val done = mutableListOf<String>()
        for (text in uris) {
            val ok = try {
                val v = ContentValues().apply { put(MediaColumns.IS_TRASHED, if (trashed) 1 else 0) }
                resolver.update(Uri.parse(text), v, null, null) > 0
            } catch (e: Exception) {
                Log.w(NdmApp.TAG, "cannot change the trash state of $text", e)
                false
            }
            if (!ok) {
                // All or none: a torrent is not to end up in two places.
                if (trashed && done.isNotEmpty()) setTrashed(done, false)
                return false
            }
            done += text
        }
        return true
    }

    // ---- helpers

    private fun isMediaStore(u: Uri) = u.authority == MediaStore.AUTHORITY

    private fun isMissing(u: Uri, e: Exception): Boolean =
        !isMediaStore(u) && (e is java.io.FileNotFoundException || e is IllegalArgumentException)

    private fun <T> query(u: Uri, column: String?, read: (android.database.Cursor) -> T): T? =
        resolver.query(u, column?.let { arrayOf(it) }, null, null, null)?.use { c ->
            if (c.moveToFirst()) read(c) else null
        }

    private fun displayName(u: Uri): String? =
        query(u, if (isMediaStore(u)) MediaColumns.DISPLAY_NAME else Document.COLUMN_DISPLAY_NAME) { it.getString(0) }

    /** A new file in the tree, below [folder]; missing folders are made. */
    private fun createDocument(tree: Uri, folder: String, name: String): Uri? {
        var parent = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))
        for (part in folder.split('/').filter { it.isNotEmpty() }) {
            parent = childFolder(tree, parent, part)
                ?: DocumentsContract.createDocument(resolver, parent, Document.MIME_TYPE_DIR, part)
                ?: throw IOException("the folder $part could not be made")
        }
        val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
        return DocumentsContract.createDocument(resolver, parent, type ?: "application/octet-stream", name)
    }

    private fun childFolder(tree: Uri, parent: Uri, name: String): Uri? {
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, DocumentsContract.getDocumentId(parent))
        val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE)
        resolver.query(children, columns, null, null, null)?.use { c ->
            while (c.moveToNext()) {
                if (c.getString(1) == name && c.getString(2) == Document.MIME_TYPE_DIR) {
                    return DocumentsContract.buildDocumentUriUsingTree(tree, c.getString(0))
                }
            }
        }
        return null
    }

    /** The errors a person can act on, in words. */
    private fun <T> words(block: () -> T): T = try {
        block()
    } catch (e: Exception) {
        Log.w(NdmApp.TAG, "saving failed", e)
        val errno = generateSequence<Throwable>(e) { it.cause }.filterIsInstance<ErrnoException>().firstOrNull()
        val reason = when {
            errno?.errno == OsConstants.ENOSPC -> "no space left on the phone"
            e is SecurityException -> "NDM may no longer write to this folder; choose it again in Settings"
            e is java.io.FileNotFoundException -> "the folder is not there any more"
            else -> e.message ?: e.javaClass.simpleName
        }
        throw HostException.Failed(reason)
    }
}
