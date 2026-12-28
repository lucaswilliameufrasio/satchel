package io.github.lucaswilliameufrasio.satchel

import androidx.activity.ComponentActivity
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import com.google.android.gms.auth.api.identity.AuthorizationRequest
import com.google.android.gms.auth.api.identity.Identity
import com.google.android.gms.common.api.Scope
import kotlinx.coroutines.CompletableDeferred

/** Play services retains the Google account authorization; no refresh token or client secret is shared. */
internal class DriveAuthorization(activity: ComponentActivity) {
    private val client = Identity.getAuthorizationClient(activity)
    private var pending: CompletableDeferred<String?>? = null
    private val consent = activity.registerForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) { result ->
        pending?.complete(runCatching { client.getAuthorizationResultFromIntent(result.data).accessToken }.getOrNull())
    }

    suspend fun token(interactive: Boolean): String? {
        val current = pending
        if (current != null) return current.await()
        val result = CompletableDeferred<String?>()
        pending = result
        try {
            val request = AuthorizationRequest.builder()
                .setRequestedScopes(listOf(Scope("https://www.googleapis.com/auth/drive.file")))
                .build()
            client.authorize(request).addOnSuccessListener { auth ->
                if (pending !== result) return@addOnSuccessListener
                val intent = auth.pendingIntent
                if (auth.hasResolution() && interactive && intent != null) {
                    runCatching { consent.launch(IntentSenderRequest.Builder(intent).build()) }.onFailure { result.complete(null) }
                } else {
                    result.complete(auth.accessToken)
                }
            }.addOnFailureListener { result.complete(null) }
            return result.await()
        } finally {
            pending = null
        }
    }
}
