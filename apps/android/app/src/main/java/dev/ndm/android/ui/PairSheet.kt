package dev.ndm.android.ui

import android.Manifest
import android.content.ClipData
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.PersistableBundle
import android.provider.Settings
import android.util.Log
import android.util.Size as PixelSize
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.lifecycle.awaitInstance
import androidx.camera.view.PreviewView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.ModalBottomSheetProperties
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.ClipEntry
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.ndm.android.Codes
import dev.ndm.android.Ndm
import dev.ndm.android.NdmApp
import dev.ndm.android.R
import dev.ndm.android.t
import dev.ndm.android.ui.theme.Radius
import dev.ndm.android.ui.theme.Space
import dev.ndm.android.ui.theme.Type
import dev.ndm.android.ui.theme.colors
import dev.ndm.core.Pairing
import dev.ndm.core.isPairingCode
import dev.ndm.core.textWith
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Sheet(title: String, onClose: () -> Unit, secret: Boolean = false, content: @Composable ColumnScope.() -> Unit) {
    val c = colors
    ModalBottomSheet(
        onClose,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        shape = RoundedCornerShape(topStart = Radius.lg, topEnd = Radius.lg),
        // No other app may record a code that lets a device in.
        properties = ModalBottomSheetProperties(
            securePolicy = if (secret) SecureFlagPolicy.SecureOn else SecureFlagPolicy.Inherit,
        ),
        containerColor = c.surface1,
        contentColor = c.ink,
        dragHandle = {
            Box(Modifier.padding(top = 10.dp).size(36.dp, 4.dp).clip(CircleShape).background(c.line))
        },
    ) {
        // A tap that went through another app's window is not an answer.
        val view = LocalView.current
        SideEffect { view.filterTouchesWhenObscured = true }
        Column(
            Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = Space.x6)
                .padding(top = Space.x4, bottom = Space.x6)
                .navigationBarsPadding(),
            Arrangement.spacedBy(Space.x4),
        ) {
            Text(title, Modifier.semantics { heading() }, c.ink, style = Type.title)
            content()
        }
    }
}

/** A pairing under way, on either side. */
@Composable
fun PairSheet(p: Pairing, onAnswer: (Boolean) -> Unit, onClose: () -> Unit) = Sheet(p.title, onClose, secret = true) {
    val c = colors
    Text(
        p.text,
        Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        if (p.failed) c.danger else c.inkMuted,
        style = Type.body,
    )
    val code = p.code
    val digits = p.digits
    when {
        code != null -> Code(code, p.secondsLeft)
        digits != null -> {
            Text(
                digits,
                Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(Radius.lg))
                    .background(c.accentSoft)
                    .padding(vertical = Space.x6)
                    // Digit by digit: "506 thousand" cannot be compared.
                    .semantics { contentDescription = digits.toList().joinToString(" ") },
                c.accent,
                style = Type.big.copy(fontSize = 46.sp, lineHeight = 54.sp),
                textAlign = TextAlign.Center,
            )
            if (p.asks) {
                Row(horizontalArrangement = Arrangement.spacedBy(Space.x2)) {
                    NdmButton(t("pair-no"), Modifier.weight(1f), look = Look.Danger) { onAnswer(false) }
                    NdmButton(t("pair-yes"), Modifier.weight(1f), look = Look.Primary) { onAnswer(true) }
                }
            }
        }
        !p.over -> CircularProgressIndicator(Modifier.align(Alignment.CenterHorizontally).padding(Space.x6), c.accent)
        !p.failed -> Box(
            Modifier.align(Alignment.CenterHorizontally).size(72.dp).clip(CircleShape).background(c.okSoft),
            Alignment.Center,
        ) { Glyph(R.drawable.ic_check, c.ok, 36.dp) }
    }
    if (p.over) NdmButton(t("pair-close"), Modifier.fillMaxWidth(), look = Look.Soft, onClick = onClose)
}

@Composable
private fun ColumnScope.Code(code: String, seconds: ULong?) {
    val c = colors
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var copied by remember(code) { mutableStateOf(false) }
    val matrix = remember(code) { Codes.make(code) }
    val label = t("pair-code-label")
    // Black on white in both themes: not every scanner reads the inverse.
    Canvas(
        Modifier
            .align(Alignment.CenterHorizontally)
            .widthIn(max = 320.dp)
            .fillMaxWidth()
            .aspectRatio(1f)
            .clip(RoundedCornerShape(Radius.lg))
            .background(Color.White)
            .padding(Space.x4)
            .clearAndSetSemantics { contentDescription = label },
    ) {
        val u = size.width / matrix.width
        for (y in 0 until matrix.height) {
            var x = 0
            while (x < matrix.width) {
                if (!matrix[x, y]) {
                    x++
                    continue
                }
                // Runs, a little too large: no hairlines between modules.
                val from = x
                while (x < matrix.width && matrix[x, y]) x++
                drawRect(Color.Black, Offset(from * u, y * u), Size((x - from) * u + 0.5f, u + 0.5f))
            }
        }
    }
    if (seconds != null) {
        val time = "%d:%02d".format(java.util.Locale.ROOT, seconds.toLong() / 60, seconds.toLong() % 60)
        Text(
            textWith("pair-expires", mapOf("time" to time)),
            Modifier.align(Alignment.CenterHorizontally),
            c.inkMuted,
            style = Type.figure,
        )
    }
    NdmButton(t(if (copied) "pair-copied" else "pair-copy"), Modifier.fillMaxWidth(), if (copied) R.drawable.ic_check else R.drawable.ic_copy) {
        val clip = ClipData.newPlainText("NDM", code)
        // A secret, if a short-lived one: not to be shown in the clipboard's preview.
        clip.description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
        scope.launch { clipboard.setClipEntry(ClipEntry(clip)) }
        copied = true
    }
}

/** "Join with a code": the camera, or the code as text. */
@Composable
fun JoinSheet(ndm: Ndm, onClose: () -> Unit) = Sheet(t("devices-join"), onClose) {
    val c = colors
    val context = LocalContext.current
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    var code by remember { mutableStateOf("") }
    var error by remember { mutableStateOf<String?>(null) }
    var scanning by remember { mutableStateOf(false) }
    var refused by remember { mutableStateOf(false) }
    val hasCamera = remember { context.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) }

    fun join(text: String) {
        code = text.trim()
        scanning = false
        ndm.scope.launch { error = ndm.ready().joinDevices(text) }
    }

    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        scanning = it
        refused = !it
    }

    if (scanning) {
        Text(t("pair-scan-help"), color = c.inkMuted, style = Type.body)
        Scanner(::join)
    } else {
        Text(t("devices-join-help"), color = c.inkMuted, style = Type.body)
        if (hasCamera) {
            NdmButton(t("pair-scan"), Modifier.fillMaxWidth(), R.drawable.ic_scan_qr_code, Look.Primary) {
                // Asked for here, where it is clear what for, and nowhere else.
                if (context.checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
                    scanning = true
                } else {
                    permission.launch(Manifest.permission.CAMERA)
                }
            }
        }
        if (refused) {
            Note(t("pair-camera-off"), R.drawable.ic_circle_alert, c.warn, c.warnSoft)
            NdmButton(t("pair-camera-allow"), Modifier.fillMaxWidth()) {
                context.startActivity(
                    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)),
                )
            }
        }
    }
    OutlinedTextField(
        code,
        {
            code = it
            error = null
        },
        Modifier.fillMaxWidth(),
        textStyle = Type.hash,
        label = { Text(t("pair-type"), style = Type.secondary) },
        placeholder = { Text(t("devices-join-placeholder"), style = Type.hash) },
        trailingIcon = {
            if (code.isEmpty()) {
                TextAction(t("add-paste"), R.drawable.ic_copy) {
                    scope.launch {
                        val clip = clipboard.getClipEntry()?.clipData
                        code = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()?.trim().orEmpty()
                    }
                }
            } else {
                IconAction(R.drawable.ic_x, t("pair-code-clear")) { code = "" }
            }
        },
        supportingText = error?.let { { Text(it, style = Type.secondary) } },
        isError = error != null,
        maxLines = 5,
        shape = RoundedCornerShape(Radius.md),
        colors = fieldColors(),
    )
    NdmButton(
        t("devices-join-go"),
        Modifier.fillMaxWidth(),
        look = if (scanning || hasCamera && code.isEmpty()) Look.Plain else Look.Primary,
        enabled = isPairingCode(code),
    ) { join(code) }
}

/** The camera picture; [onCode] is called once, with the first pairing code in it. */
@Composable
private fun Scanner(onCode: (String) -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val view = remember { PreviewView(context).apply { scaleType = PreviewView.ScaleType.FILL_CENTER } }
    val worker = remember { Executors.newSingleThreadExecutor() }
    var provider by remember { mutableStateOf<ProcessCameraProvider?>(null) }
    DisposableEffect(Unit) {
        onDispose {
            provider?.unbindAll()
            worker.shutdown()
        }
    }
    LaunchedEffect(Unit) {
        val found = AtomicBoolean(false)
        val analysis = ImageAnalysis.Builder()
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            // The code has many modules: 640 x 480 is not enough for them.
            .setResolutionSelector(
                ResolutionSelector.Builder()
                    .setResolutionStrategy(
                        ResolutionStrategy(PixelSize(1280, 960), ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER),
                    )
                    .build(),
            )
            .build()
        analysis.setAnalyzer(worker) { image ->
            image.use {
                val plane = it.planes[0]
                val bytes = ByteArray(plane.buffer.remaining()).also(plane.buffer::get)
                val text = Codes.read(bytes, plane.rowStride, it.width, minOf(it.height, bytes.size / plane.rowStride))
                if (text != null && isPairingCode(text) && found.compareAndSet(false, true)) {
                    view.post { onCode(text) }
                }
            }
        }
        val preview = Preview.Builder().build().also { it.surfaceProvider = view.surfaceProvider }
        try {
            val p = ProcessCameraProvider.awaitInstance(context)
            provider = p
            val camera = if (p.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) {
                CameraSelector.DEFAULT_BACK_CAMERA
            } else {
                CameraSelector.DEFAULT_FRONT_CAMERA
            }
            p.unbindAll()
            p.bindToLifecycle(owner, camera, preview, analysis)
        } catch (e: Exception) {
            // The text field below still works.
            Log.w(NdmApp.TAG, "no camera", e)
        }
    }
    Box(
        Modifier.fillMaxWidth().aspectRatio(1f).clip(RoundedCornerShape(Radius.lg)).background(colors.surface2),
        Alignment.Center,
    ) {
        AndroidView({ view }, Modifier.fillMaxSize())
        // Where to put the code.
        val accent = colors.accent
        Canvas(Modifier.fillMaxSize().padding(Space.x8).clearAndSetSemantics {}) {
            val len = size.width / 5
            val w = 4.dp.toPx()
            for ((x, sx) in listOf(0f to 1f, size.width to -1f)) {
                for ((y, sy) in listOf(0f to 1f, size.height to -1f)) {
                    drawLine(accent, Offset(x - sx * w / 2, y), Offset(x + sx * len, y), w)
                    drawLine(accent, Offset(x, y - sy * w / 2), Offset(x, y + sy * len), w)
                }
            }
        }
    }
}
