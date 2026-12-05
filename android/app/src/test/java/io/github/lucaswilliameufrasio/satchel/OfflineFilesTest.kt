package io.github.lucaswilliameufrasio.satchel

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class OfflineFilesTest {
    @get:Rule val folder = TemporaryFolder()

    @Test fun onlyFilesInDownloadedFoldersAreOfferedWithoutTheNetwork() {
        val first = folder.newFolder("work")
        val other = folder.newFolder("work-fotos")
        val privateFile = folder.newFile("grant.enc")
        File(first, "nota.txt").writeText("local")
        File(other, "foto.jpg").writeText("photo")
        Files.createSymbolicLink(File(first, "link").toPath(), privateFile.toPath())
        assertEquals(listOf("foto.jpg", "nota.txt"), downloadedFiles(folder.root).map { it.name }.sorted())
    }
}
