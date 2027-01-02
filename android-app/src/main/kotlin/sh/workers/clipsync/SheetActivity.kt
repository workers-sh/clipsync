package sh.workers.clipsync

import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.annotation.DrawableRes
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

private val TOKEN = Regex("[a-zA-Z0-9._-]{16,256}")
private const val FEW_CLIPS = 4

/** The panel that the tile opens. */
class SheetActivity : ComponentActivity() {
    private var scanning by mutableStateOf(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        scanning = savedInstanceState?.getBoolean("scan") ?: intent.getBooleanExtra("scan", false)
        setContent { Theme { Sheet(scanning, { scanning = it }, ::finish) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        scanning = intent.getBooleanExtra("scan", false)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean("scan", scanning)
    }
}

@Composable
private fun Theme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val context = LocalContext.current
    val colors = when {
        Build.VERSION.SDK_INT >= 31 && dark -> dynamicDarkColorScheme(context)
        Build.VERSION.SDK_INT >= 31 -> dynamicLightColorScheme(context)
        dark -> darkColorScheme()
        else -> lightColorScheme()
    }
    MaterialTheme(colors, content = content)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Sheet(scanning: Boolean, scan: (Boolean) -> Unit, close: () -> Unit) {
    var status by remember { mutableStateOf<Status?>(null) }
    var loaded by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(owner) {
        owner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                status = Agent.request("/status")
                loaded = true
                delay(1000)
            }
        }
    }
    val send: (String) -> Unit = { command -> scope.launch { status = Agent.request(command) } }

    ModalBottomSheet(onDismissRequest = close, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
        Column(
            Modifier
                .fillMaxWidth()
                .animateContentSize()
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            val now = status
            when {
                scanning -> AddComputer({ scan(false) }, { status = it })
                now != null -> Overview(now, send) { scan(true) }
                loaded -> NotRunning()
                else -> Header("Подключаюсь…") {}
            }
        }
    }
}

// MARK: - Overview

@Composable
private fun Overview(status: Status, send: (String) -> Unit, add: () -> Unit) {
    Header(summary(status)) {
        Switch(
            checked = !status.paused,
            onCheckedChange = { send(if (it) "/resume" else "/pause") },
            modifier = Modifier.semantics { contentDescription = "Синхронизация" },
        )
    }

    var removing by remember { mutableStateOf<Computer?>(null) }
    Group("Компьютеры") {
        status.computers.forEach { c ->
            Item(
                R.drawable.ic_computer,
                c.name.ifEmpty { "Ищу компьютер…" },
                when {
                    c.name.isEmpty() -> "Он должен быть включён и в той же сети Wi-Fi"
                    c.wrongToken -> "Токен изменился, отсканируйте QR заново"
                    c.online -> "На связи · ${c.ip}"
                    else -> "Не отвечает · ${c.ip}"
                },
                tint = if (c.online) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outline,
            ) {
                IconButton(onClick = { removing = c }) {
                    Icon(painterResource(R.drawable.ic_delete), "Отключить ${c.name}")
                }
            }
        }
        if (status.computers.isEmpty()) {
            Item(
                R.drawable.ic_computer,
                "Пока ни одного",
                if (status.stranger != null) "Рядом есть ClipSync: ${status.stranger}" else "Подключите по QR-коду",
            )
        }
    }
    Button(onClick = add, modifier = Modifier.fillMaxWidth()) {
        Icon(painterResource(R.drawable.ic_add), null, Modifier.size(20.dp))
        Text("Подключить компьютер", Modifier.padding(start = 8.dp))
    }

    Group("Настройки") {
        Toggle(R.drawable.ic_screenshot, "Отправлять скриншоты", "Сразу, как сделаны", status.screenshots) {
            send("/autoscreenshot/" + if (it) "on" else "off")
        }
        Toggle(
            R.drawable.ic_lock,
            "Не отправлять пароли",
            "Те, что пометил менеджер паролей",
            status.skipPasswords,
        ) { send("/skipsensitive/" + if (it) "on" else "off") }
    }

    if (status.clips.isNotEmpty()) {
        var all by rememberSaveable { mutableStateOf(false) }
        Group("Последнее") {
            (if (all) status.clips else status.clips.take(FEW_CLIPS)).forEach { ClipItem(it) }
        }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            if (status.clips.size > FEW_CLIPS) {
                TextButton(onClick = { all = !all }) { Text(if (all) "Свернуть" else "Показать все") }
            }
            TextButton(onClick = { send("/clear-history") }) { Text("Очистить") }
        }
    }

    removing?.let { c ->
        val together = status.computers.count { it.pairing == c.pairing } > 1
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text("Отключить ${c.name.ifEmpty { "компьютер" }}?") },
            text = {
                Text(
                    if (together) {
                        "Отключатся все компьютеры с этим же токеном. Вернуть их можно, отсканировав QR-код."
                    } else {
                        "Вернуть его можно, отсканировав QR-код."
                    },
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    send("/unpair/${c.pairing}")
                    removing = null
                }) { Text("Отключить") }
            },
            dismissButton = { TextButton(onClick = { removing = null }) { Text("Отмена") } },
        )
    }
}

@Composable
private fun ClipItem(clip: Clip) {
    val context = LocalContext.current
    Item(
        if (clip.sent) R.drawable.ic_up else R.drawable.ic_down,
        clip.preview,
        "${DateUtils.getRelativeTimeSpanString(clip.time)} · ${Formatter.formatShortFileSize(context, clip.size)}",
    )
}

@Composable
private fun NotRunning() {
    Header("Не запущен") {}
    Text(
        "Фоновая часть ClipSync на телефоне не отвечает. Включите модуль в KernelSU Manager и перезагрузите телефон.",
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

// MARK: - New computer

@Composable
private fun AddComputer(back: () -> Unit, paired: (Status) -> Unit) {
    BackHandler(onBack = back)
    val scope = rememberCoroutineScope()
    var problem by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var typing by rememberSaveable { mutableStateOf(false) }
    var token by rememberSaveable { mutableStateOf("") }

    fun use(code: String) {
        if (busy) return
        if (!TOKEN.matches(code)) {
            problem = "Это не код ClipSync"
            return
        }
        busy = true
        scope.launch {
            val status = Agent.request("/pair/$code")
            problem = when (status?.error) {
                null -> if (status == null) "ClipSync на телефоне не запущен" else null
                "known" -> null // already there, which is just as good
                "full" -> "Слишком много компьютеров, сначала отключите лишний"
                else -> "Этот токен не подходит"
            }
            busy = false
            if (status != null && problem == null) {
                paired(status)
                back()
            }
        }
    }

    Row(verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = back) { Icon(painterResource(R.drawable.ic_back), "Назад") }
        Text("Новый компьютер", Modifier.padding(start = 8.dp), style = MaterialTheme.typography.headlineSmall)
    }
    if (typing) {
        OutlinedTextField(
            value = token,
            onValueChange = {
                token = it.trim()
                problem = null
            },
            modifier = Modifier.fillMaxWidth(),
            label = { Text("Токен с компьютера") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(
                capitalization = KeyboardCapitalization.None,
                autoCorrectEnabled = false,
                imeAction = ImeAction.Done,
            ),
            keyboardActions = KeyboardActions(onDone = { use(token) }),
        )
    } else {
        Scanner(Modifier.fillMaxWidth().widthIn(max = 420.dp).aspectRatio(1f), ::use)
    }
    Text(
        problem ?: "Откройте ClipSync на компьютере, страница «Подключение». На Linux и macOS: clipsync-desktop --pair",
        color = if (problem != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (typing) Button(onClick = { use(token) }, enabled = token.isNotEmpty() && !busy) { Text("Подключить") }
        TextButton(onClick = {
            typing = !typing
            problem = null
        }) { Text(if (typing) "Сканировать QR" else "Ввести токен вручную") }
    }
}

// MARK: - Building blocks

@Composable
private fun Header(state: String, control: @Composable () -> Unit) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f)) {
            Text("ClipSync", style = MaterialTheme.typography.headlineSmall)
            Text(state, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        control()
    }
}

@Composable
private fun Group(title: String, content: @Composable ColumnScope.() -> Unit) {
    Column {
        Text(
            title,
            Modifier.padding(start = 8.dp, bottom = 8.dp),
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.primary,
        )
        Surface(shape = RoundedCornerShape(24.dp), color = Color.Transparent) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp), content = content)
        }
    }
}

@Composable
private fun Item(
    @DrawableRes icon: Int,
    title: String,
    sub: String,
    modifier: Modifier = Modifier,
    tint: Color = MaterialTheme.colorScheme.onSurfaceVariant,
    control: (@Composable () -> Unit)? = null,
) {
    ListItem(
        headlineContent = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        supportingContent = { Text(sub) },
        leadingContent = { Icon(painterResource(icon), null, tint = tint) },
        trailingContent = control,
        colors = ListItemDefaults.colors(containerColor = MaterialTheme.colorScheme.surfaceContainerHigh),
        modifier = modifier,
    )
}

@Composable
private fun Toggle(@DrawableRes icon: Int, title: String, sub: String, on: Boolean, set: (Boolean) -> Unit) {
    Item(icon, title, sub, Modifier.clickable { set(!on) }) {
        Switch(checked = on, onCheckedChange = set, modifier = Modifier.semantics { contentDescription = title })
    }
}
