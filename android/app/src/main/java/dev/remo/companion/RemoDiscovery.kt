package dev.remo.companion

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo

data class DiscoveredHost(
    val serviceName: String,
    val displayName: String,
    val hostIp: String,
    val controlPort: Int,
    val codecs: String
)

/**
 * Автопошук Windows-хостів Remo у локальній мережі через системний NsdManager (_remo._tcp.).
 */
class RemoDiscovery(context: Context, private val onHostsChanged: (List<DiscoveredHost>) -> Unit) {
    private val nsd = context.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val hosts = linkedMapOf<String, DiscoveredHost>()
    private var discovering = false

    private val listener = object : NsdManager.DiscoveryListener {
        override fun onStartDiscoveryFailed(serviceType: String?, errorCode: Int) {
            discovering = false
        }

        override fun onStopDiscoveryFailed(serviceType: String?, errorCode: Int) {
            discovering = false
        }

        override fun onDiscoveryStarted(serviceType: String?) {
            discovering = true
        }

        override fun onDiscoveryStopped(serviceType: String?) {
            discovering = false
        }

        override fun onServiceFound(serviceInfo: NsdServiceInfo) {
            @Suppress("DEPRECATION")
            nsd.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                override fun onResolveFailed(info: NsdServiceInfo?, errorCode: Int) {}
                override fun onServiceResolved(info: NsdServiceInfo) {
                    @Suppress("DEPRECATION")
                    val ip = info.host?.hostAddress ?: return
                    val nameAttr = info.attributes["name"]?.decodeToString() ?: info.serviceName
                    val codecsAttr = info.attributes["codecs"]?.decodeToString() ?: "h264"
                    synchronized(hosts) {
                        hosts[info.serviceName] = DiscoveredHost(
                            serviceName = info.serviceName,
                            displayName = nameAttr,
                            hostIp = ip,
                            controlPort = info.port,
                            codecs = codecsAttr
                        )
                        onHostsChanged(hosts.values.toList())
                    }
                }
            })
        }

        override fun onServiceLost(serviceInfo: NsdServiceInfo) {
            synchronized(hosts) {
                hosts.remove(serviceInfo.serviceName)
                onHostsChanged(hosts.values.toList())
            }
        }
    }

    fun start() {
        if (discovering) return
        try {
            nsd.discoverServices("_remo._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (_: Throwable) {
        }
    }

    fun stop() {
        if (!discovering) return
        try {
            nsd.stopServiceDiscovery(listener)
        } catch (_: Throwable) {
        }
        discovering = false
    }
}
