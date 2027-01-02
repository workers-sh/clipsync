package sh.workers.clipsync

import android.content.ContentProvider
import android.content.ContentValues
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import android.os.RemoteException
import android.util.Log
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject

private const val LINK = "sh.workers.clipsync.link"
private const val CONTROL_PORT = 45892
private const val SHELL_UID = 2000

data class Computer(
    val pairing: String,
    /** Empty until the computer is found. */
    val name: String,
    val ip: String,
    val online: Boolean,
    val wrongToken: Boolean,
)

data class Clip(val sent: Boolean, val type: String, val size: Long, val preview: String, val time: Long)

/** What the agent reports; see ClipSyncAndroid.buildStatusJson. */
data class Status(
    val paused: Boolean,
    val screenshots: Boolean,
    val skipPasswords: Boolean,
    val computers: List<Computer>,
    /** A computer nearby that we have no token for. */
    val stranger: String?,
    val clips: List<Clip>,
    /** What was wrong with the last command. */
    val error: String?,
) {
    val online get() = computers.filter { it.online }

    companion object {
        fun parse(text: String): Status {
            val o = JSONObject(text)
            val peers = o.getJSONArray("peers").let { a -> List(a.length()) { a.getJSONObject(it) } }.map {
                Computer(
                    it.getString("pairing"),
                    it.getString("id"),
                    it.getString("ip"),
                    it.getBoolean("reachable"),
                    it.getBoolean("wrongToken"),
                )
            }
            val waiting = o.getJSONArray("pairings").let { a -> List(a.length()) { a.getString(it) } }
                .filter { tag -> peers.none { it.pairing == tag } }
                .map { Computer(it, "", "", online = false, wrongToken = false) }
            val clips = o.getJSONArray("history").let { a -> List(a.length()) { a.getJSONObject(it) } }.map {
                Clip(
                    it.getString("dir") == "tx",
                    it.getString("type"),
                    it.getLong("size"),
                    it.getString("preview"),
                    it.getLong("ts") * 1000,
                )
            }
            return Status(
                paused = o.getBoolean("paused"),
                screenshots = o.getBoolean("autoScreenshots"),
                skipPasswords = o.getBoolean("skipSensitive"),
                computers = peers.sortedWith(compareBy({ !it.online }, { it.name })) + waiting,
                stranger = if (o.isNull("strangerIp")) null else o.getString("strangerIp"),
                clips = clips,
                error = if (o.has("error")) o.getString("error") else null,
            )
        }
    }
}

/** Talks to the agent, which runs as the shell user and does all the work. */
object Agent {
    private val binder = MutableStateFlow<IBinder?>(null)
    private val connecting = Mutex()

    fun connected(link: IBinder) {
        binder.value = link
    }

    /** Runs a command; null if the agent is not running. */
    suspend fun request(command: String): Status? = withContext(Dispatchers.IO) {
        // A dead link shows only when used, so try once more with a new one.
        repeat(2) {
            val link = binder.value ?: connect() ?: return@withContext null
            try {
                return@withContext Status.parse(call(link, command))
            } catch (e: RemoteException) {
                binder.compareAndSet(link, null)
            } catch (e: Exception) {
                Log.w("ClipSync", "Agent: $e")
                binder.compareAndSet(link, null)
                return@withContext null
            }
        }
        null
    }

    private fun call(link: IBinder, command: String): String {
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        try {
            data.writeInterfaceToken(LINK)
            data.writeString(command)
            link.transact(IBinder.FIRST_CALL_TRANSACTION, data, reply, 0)
            reply.readException()
            return reply.readString().orEmpty()
        } finally {
            data.recycle()
            reply.recycle()
        }
    }

    /** An app cannot look the agent up, so it knocks, and the agent brings its link to [AgentLink]. */
    private suspend fun connect(): IBinder? = connecting.withLock {
        binder.value?.let { return it }
        try {
            Socket().use {
                it.connect(InetSocketAddress("127.0.0.1", CONTROL_PORT), 500)
                it.soTimeout = 1000
                it.getOutputStream().write("POST /app HTTP/1.0\r\n\r\n".toByteArray())
                it.getInputStream().read()
            }
        } catch (_: IOException) {
            return null
        }
        withTimeoutOrNull(3000) { binder.filterNotNull().first() }
    }
}

class AgentLink : ContentProvider() {
    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        val caller = Binder.getCallingUid()
        if (caller != SHELL_UID && caller != Process.ROOT_UID) throw SecurityException("not the agent")
        if (method == "link") extras?.getBinder("binder")?.let(Agent::connected)
        return null
    }

    override fun query(uri: Uri, p: Array<String>?, s: String?, a: Array<String>?, o: String?) = null
    override fun getType(uri: Uri) = null
    override fun insert(uri: Uri, values: ContentValues?) = null
    override fun delete(uri: Uri, s: String?, a: Array<String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, s: String?, a: Array<String>?) = 0
}
