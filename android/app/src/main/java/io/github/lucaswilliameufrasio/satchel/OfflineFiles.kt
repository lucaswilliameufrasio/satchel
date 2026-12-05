package io.github.lucaswilliameufrasio.satchel

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.nio.file.Files

/** Enumerate the app's work copies. Never follow links or open a repository. */
internal fun downloadedFiles(filesDir: File): List<File> {
    val roots = filesDir.listFiles().orEmpty().filter {
        it.name == "work" || it.name.matches(Regex("work-[a-z0-9-]{1,64}"))
    }
    return roots.flatMap { root ->
        root.walkTopDown().onEnter { !Files.isSymbolicLink(it.toPath()) }
            .filter { !Files.isSymbolicLink(it.toPath()) && it.isFile }.toList()
    }.sortedBy { it.path }
}

@Composable
internal fun OfflineFiles(filesDir: File, back: () -> Unit) {
    val resolver = LocalContext.current.contentResolver
    val scope = rememberCoroutineScope()
    var files by remember { mutableStateOf<List<File>?>(null) }
    var selected by androidx.compose.runtime.saveable.rememberSaveable { mutableStateOf<String?>(null) }
    var message by remember { mutableIntStateOf(0) }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        val file = selected?.let(::File)
        if (uri != null && file != null) {
            scope.launch {
                val copied = withContext(Dispatchers.IO) {
                    runCatching {
                        require(file.canonicalFile == file && file.toPath().startsWith(filesDir.toPath()))
                        file.inputStream().use { input ->
                            requireNotNull(resolver.openOutputStream(uri)).use { output -> input.copyTo(output) }
                        }
                    }.isSuccess
                }
                message = if (copied) R.string.offline_saved else R.string.offline_copy_failed
            }
        }
        selected = null
    }
    LaunchedEffect(filesDir) { files = withContext(Dispatchers.IO) { downloadedFiles(filesDir) } }
    PhoneScaffold(title = stringResource(R.string.offline_files), onBack = back) { padding ->
        LazyColumn(Modifier.padding(padding)) {
            item { Text(stringResource(R.string.offline_explanation)) }
            if (message != 0) item { Text(stringResource(message)) }
            val listed = files
            if (listed == null) {
                item { androidx.compose.material3.LinearProgressIndicator() }
            } else if (listed.isEmpty()) {
                item { Text(stringResource(R.string.offline_empty)) }
            } else {
                items(listed, key = { it.path }) { file ->
                    TextButton(onClick = { selected = file.path; save.launch(file.name) }) {
                        Text(file.relativeTo(filesDir).path.removePrefix("work/"))
                    }
                }
            }
        }
    }
}
