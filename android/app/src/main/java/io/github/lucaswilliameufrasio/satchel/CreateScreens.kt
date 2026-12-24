package io.github.lucaswilliameufrasio.satchel

import io.github.lucaswilliameufrasio.satchel.ui.satchel
import io.github.lucaswilliameufrasio.satchel.ui.ProductCard
import io.github.lucaswilliameufrasio.satchel.ui.PrimaryButton
import io.github.lucaswilliameufrasio.satchel.ui.ProductTextField
import io.github.lucaswilliameufrasio.satchel.ui.FailureText
import androidx.compose.material3.MaterialTheme
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.foundation.layout.Arrangement
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.BitmapFactory
import android.os.PersistableBundle
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import kotlinx.coroutines.launch
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.annotation.StringRes
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp

/** What the holder screen shows while it waits. */
internal data class HoldOffer(
    val code: String,
    val address: String,
    val fingerprint: String,
    val invite: String,
)

/** The other device, after it passed the code check. */
internal data class HoldApproval(
    val deviceName: String,
    val os: String,
    val peerAddress: String,
    val code: String,
)

@Composable
internal fun CreateScreen(
    form: CreateForm,
    onForm: (CreateForm) -> Unit,
    onBack: () -> Unit,
    onSubmit: () -> Unit,
) {
    val plain = KeyboardOptions(
        capitalization = KeyboardCapitalization.None,
        autoCorrectEnabled = false,
    )
    val enabled = !form.busy
    val restoring = form.recoveryPassword != null
    PhoneScaffold(title = stringResource(if (restoring) R.string.restore_existing else R.string.create_title), onBack = onBack, backEnabled = enabled) { padding ->
        Column(
            modifier = Modifier.fillMaxSize().padding(padding).padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState()),
        ) {
            if (restoring) {
                Field(R.string.recovery_title, form.recoveryPassword.orEmpty(), enabled, plain, secret = true) { onForm(form.copy(recoveryPassword = it, failed = false)) }
            } else {
                Text(stringResource(R.string.create_note), color = satchel.secondary)
            }
            Row(
                modifier = Modifier.padding(top = 12.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for (choice in StorageChoice.entries.filter { it != StorageChoice.Drive }) {
                    val chosen = form.storage == choice
                    FilterChip(
                        selected = chosen,
                        onClick = { onForm(form.copy(storage = choice, failed = false)) },
                        enabled = enabled,
                        label = { Text((if (chosen) "● " else "") + stringResource(choice.label)) },
                        colors = FilterChipDefaults.filterChipColors(
                            selectedContainerColor = satchel.selected,
                            selectedLabelColor = satchel.ink,
                        ),
                        modifier = Modifier.semantics { selected = chosen },
                    )
                }
            }
            if (BuildConfig.GOOGLE_DRIVE_ENABLED) {
                FilterChip(selected = form.storage == StorageChoice.Drive, enabled = enabled, onClick = { onForm(form.copy(storage = StorageChoice.Drive, failed = false)) }, label = { Text(stringResource(R.string.google_drive)) })
            }
            if (form.storage == StorageChoice.Drive) {
                Text(stringResource(R.string.google_drive_note))
            } else if (form.storage == StorageChoice.Folder) {
                Text(stringResource(R.string.create_folder_note), color = satchel.secondary, modifier = Modifier.padding(top = 8.dp))
            } else {
                Text(stringResource(R.string.create_object_note), color = satchel.secondary, modifier = Modifier.padding(top = 8.dp))
                Field(R.string.field_endpoint, form.endpoint, enabled, plain) { onForm(form.copy(endpoint = it, failed = false)) }
                Field(R.string.field_bucket, form.bucket, enabled, plain) { onForm(form.copy(bucket = it, failed = false)) }
                Field(R.string.field_region, form.region, enabled, plain) { onForm(form.copy(region = it, failed = false)) }
                Field(R.string.field_prefix, form.prefix, enabled, plain) { onForm(form.copy(prefix = it, failed = false)) }
                Field(R.string.field_maintenance_key, form.accessKeyId, enabled, plain) { onForm(form.copy(accessKeyId = it, failed = false)) }
                Field(R.string.field_maintenance_secret, form.secretAccessKey, enabled, plain, secret = true) { onForm(form.copy(secretAccessKey = it, failed = false)) }
                if (!restoring) {
                    Field(R.string.field_device_key, form.deviceAccessKeyId, enabled, plain) { onForm(form.copy(deviceAccessKeyId = it, failed = false)) }
                    Field(R.string.field_device_secret, form.deviceSecretAccessKey, enabled, plain, secret = true) { onForm(form.copy(deviceSecretAccessKey = it, failed = false)) }
                }
                if (form.storage == StorageChoice.R2) {
                    Field(R.string.field_cloudflare_token, form.cloudflareToken, enabled, plain, secret = true) { onForm(form.copy(cloudflareToken = it, failed = false)) }
                    Text(stringResource(R.string.cloudflare_token_note), color = satchel.secondary, modifier = Modifier.padding(top = 8.dp))
                }
            }
            if (form.failed) {
                FailureText(stringResource(createFailureCopy(form.reason)), modifier = Modifier.padding(top = 12.dp))
            }
            PrimaryButton(
                stringResource(if (form.busy) R.string.catalog_loading else if (restoring) R.string.restore_existing else R.string.create),
                onClick = onSubmit,
                enabled = enabled && createFormComplete(form),
                modifier = Modifier.padding(top = 16.dp, bottom = 32.dp),
            )
        }
    }
}

@Composable
internal fun DeviceAccessList(manage: (String) -> String) {
    val scope = rememberCoroutineScope()
    var entries by remember { mutableStateOf(emptyList<Pair<String, String>>()) }
    var selection by remember { mutableStateOf<Pair<String, String>?>(null) }
    var busy by remember { mutableStateOf(true) }
    var failed by remember { mutableStateOf(false) }
    suspend fun load(remove: String) {
        busy = true
        val result = kotlinx.coroutines.withContext(kotlinx.coroutines.Dispatchers.IO) {
            runCatching {
                val array = org.json.JSONArray(manage(remove))
                List(array.length()) { index ->
                    val row = array.getJSONObject(index)
                    row.getString("key") to row.getString("name")
                }
            }
        }
        failed = result.isFailure
        result.onSuccess { entries = it }
        busy = false
    }
    androidx.compose.runtime.LaunchedEffect(Unit) { load("") }
    Column {
        Text(stringResource(R.string.paired_keys))
        when {
            busy -> androidx.compose.material3.LinearProgressIndicator()
            failed -> androidx.compose.material3.TextButton(onClick = { scope.launch { load("") } }) { Text(stringResource(R.string.access_retry)) }
            entries.isEmpty() -> Text(stringResource(R.string.no_paired_keys))
            else -> for (entry in entries) {
                androidx.compose.material3.TextButton(onClick = { selection = entry }) {
                    Text(stringResource(R.string.remove_named, entry.second))
                }
            }
        }
    }
    selection?.let { entry ->
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { selection = null },
            title = { Text(stringResource(R.string.remove_named, entry.second)) },
            text = { Text(stringResource(R.string.remove_effect)) },
            dismissButton = { androidx.compose.material3.TextButton(onClick = { selection = null }) { Text(stringResource(android.R.string.cancel)) } },
            confirmButton = { androidx.compose.material3.TextButton(onClick = {
                selection = null
                scope.launch { load(entry.first) }
            }) { Text(stringResource(R.string.remove_access)) } },
        )
    }
}

@Composable
internal fun AuthorizeScreen(
    endpoint: String,
    onBack: () -> Unit,
    authorize: suspend (String, String, String, String) -> Boolean,
) {
    var password by remember { mutableStateOf("") }
    var key by remember { mutableStateOf("") }
    var secret by remember { mutableStateOf("") }
    var token by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val r2 = android.net.Uri.parse(endpoint).host?.endsWith(".r2.cloudflarestorage.com") == true
    PhoneScaffold(title = stringResource(R.string.show_invite), onBack = onBack, backEnabled = !busy) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).padding(horizontal = 20.dp).verticalScroll(rememberScrollState())) {
            Text(stringResource(if (endpoint == "gdrive") R.string.google_drive_note else R.string.verify_owner))
            Text(endpoint)
            Field(R.string.recovery_title, password, !busy, KeyboardOptions.Default, true) { password = it }
            if (endpoint != "gdrive") {
                Field(R.string.field_maintenance_key, key, !busy, KeyboardOptions.Default) { key = it }
                Field(R.string.field_maintenance_secret, secret, !busy, KeyboardOptions.Default, true) { secret = it }
            }
            if (r2) {
                Field(R.string.required_cloudflare_token, token, !busy, KeyboardOptions.Default, true) { token = it }
            }
            if (failed) FailureText(stringResource(R.string.verify_failed))
            PrimaryButton(stringResource(R.string.verify_button), enabled = !busy, onClick = {
                busy = true
                scope.launch {
                    failed = !authorize(password, key, secret, token)
                    busy = false
                }
            })
        }
    }
}

@Composable
private fun Field(
    @StringRes label: Int,
    value: String,
    enabled: Boolean,
    keyboard: KeyboardOptions,
    secret: Boolean = false,
    onValue: (String) -> Unit,
) {
    ProductTextField(
        value = value,
        onValueChange = onValue,
        enabled = enabled,
        label = stringResource(label),
        keyboardOptions = keyboard,
        visualTransformation = if (secret) PasswordVisualTransformation() else androidx.compose.ui.text.input.VisualTransformation.None,
        modifier = Modifier.fillMaxWidth().padding(top = 12.dp),
    )
}

@Composable
internal fun RecoveryScreen(password: String, @StringRes warning: Int?, onDone: () -> Unit) {
    // Leaving this screen any other way would lose the only copy the person was shown.
    BackHandler(enabled = true) {}
    val context = LocalContext.current
    val clipLabel = stringResource(R.string.recovery_clip_label)
    PhoneScaffold(title = stringResource(R.string.recovery_title), onBack = null) { padding ->
        Column(
            modifier = Modifier.fillMaxSize().padding(padding).padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(stringResource(R.string.recovery_note), color = satchel.secondary)
            if (warning != null) {
                // A missing protection is a warning, not a failure: the repository was created.
                Text(stringResource(warning), color = satchel.warning, fontWeight = FontWeight.SemiBold)
            }
            ProductCard {
                Text(
                    groupedHex(password),
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.titleMedium,
                )
            }
            Text(stringResource(R.string.recovery_spaces), color = satchel.secondary)
            TextButton(onClick = { copySensitive(context, clipLabel, password) }) {
                Text(stringResource(R.string.copy))
            }
            PrimaryButton(stringResource(R.string.saved_it), onClick = onDone, modifier = Modifier.padding(bottom = 32.dp))
        }
    }
}

@Composable
internal fun HoldScreen(
    offer: HoldOffer,
    approval: HoldApproval?,
    busy: Boolean,
    failed: Boolean,
    qr: ByteArray?,
    onApprove: () -> Unit,
    onDeny: () -> Unit,
    onBack: () -> Unit,
) {
    PhoneScaffold(title = stringResource(R.string.invite_title), onBack = onBack, backEnabled = !busy) { padding ->
        Column(
            modifier = Modifier.fillMaxSize().padding(padding).padding(horizontal = 20.dp)
                .verticalScroll(rememberScrollState()),
        ) {
            if (approval == null) {
                Text(stringResource(R.string.invite_waiting), color = satchel.secondary)
                val bitmap = qr?.let { BitmapFactory.decodeByteArray(it, 0, it.size) }
                if (bitmap != null) {
                    Image(
                        bitmap = bitmap.asImageBitmap(),
                        contentDescription = stringResource(R.string.invite_qr_description),
                        modifier = Modifier.size(240.dp).padding(top = 12.dp),
                    )
                }
                Text(stringResource(R.string.invite_code, offer.code), modifier = Modifier.padding(top = 12.dp))
                Text(stringResource(R.string.invite_address, offer.address))
                Text(stringResource(R.string.invite_fingerprint, groupedHex(offer.fingerprint)))
                Text(stringResource(R.string.invite_note), modifier = Modifier.padding(top = 12.dp))
            } else {
                Text(stringResource(R.string.invite_device, approval.deviceName))
                Text(stringResource(R.string.card_system, io.github.lucaswilliameufrasio.satchel.catalog.osLabel(approval.os)))
                Text(stringResource(R.string.invite_address, approval.peerAddress))
                Text(stringResource(R.string.invite_code_typed, approval.code))
                Text(
                    stringResource(R.string.invite_code_here, offer.code),
                    style = MaterialTheme.typography.titleMedium,
                    modifier = Modifier.padding(top = 12.dp),
                )
                Text(stringResource(R.string.approve_check), color = satchel.secondary)
                if (failed) {
                    FailureText(stringResource(R.string.approve_failed), modifier = Modifier.padding(top = 12.dp))
                }
                PrimaryButton(stringResource(R.string.approve), onClick = onApprove, enabled = !busy, modifier = Modifier.padding(top = 16.dp))
                TextButton(onClick = onDeny, enabled = !busy) {
                    Text(stringResource(R.string.deny))
                }
            }
        }
    }
}

/** Copy [text] and mark the clip sensitive so the system hides it in previews. */
private fun copySensitive(context: Context, label: String, text: String) {
    val manager = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    val clip = ClipData.newPlainText(label, text)
    clip.description.extras = PersistableBundle().apply {
        putBoolean("android.content.extra.IS_SENSITIVE", true)
    }
    manager.setPrimaryClip(clip)
}

@Composable
internal fun RecoveryChangeScreen(busy: Boolean, failed: Boolean, onChange: () -> Unit, onBack: () -> Unit) {
    PhoneScaffold(title = stringResource(R.string.recovery_change_title), onBack = onBack, backEnabled = !busy) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding).padding(horizontal = 20.dp)) {
            Text(stringResource(R.string.recovery_change_note), color = satchel.secondary)
            if (failed) {
                FailureText(stringResource(R.string.recovery_change_failed), modifier = Modifier.padding(top = 12.dp))
            }
            PrimaryButton(
                stringResource(if (busy) R.string.changing else R.string.change_now),
                onClick = onChange,
                enabled = !busy,
                modifier = Modifier.padding(top = 16.dp),
            )
        }
    }
}

/** Hex in groups of four, to read it back. The spaces are not part of the value. */
internal fun groupedHex(hex: String): String = hex.chunked(4).joinToString(" ")
