package dev.remo.companion

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import java.net.Inet4Address
import java.util.ArrayDeque

data class DiscoveredHost(
    val serviceName: String,
    val displayName: String,
    val hostIp: String,
    val controlPort: Int,
    val codecs: String
)

/**
 * Автопошук Windows-хостів Remo у локальній мережі через системний NsdManager (_remo._tcp.).
 * Серіалізує resolveService(), відстежує покоління сканування та надає перевагу IPv4.
 */
class RemoDiscovery(context: Context, private val onHostsChanged: (List<DiscoveredHost>) -> Unit) {
    private val appContext = context.applicationContext
    private val nsd = appContext.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val lock = Any()
    private val hosts = linkedMapOf<String, DiscoveredHost>()
    private val resolveQueue = ArrayDeque<NsdServiceInfo>()
    private var resolving = false
    private var discovering = false
    private var generation: Long = 0L
    private var activeListener: NsdManager.DiscoveryListener? = null

    private fun enqueueResolve(serviceInfo: NsdServiceInfo) {
        val toResolve: Pair<Long, NsdServiceInfo>?
        synchronized(lock) {
            if (resolveQueue.none { it.serviceName == serviceInfo.serviceName }) {
                resolveQueue.addLast(serviceInfo)
            }
            if (!resolving) {
                resolving = true
                val next = resolveQueue.pollFirst()
                toResolve = if (next != null) generation to next else {
                    resolving = false
                    null
                }
            } else {
                toResolve = null
            }
        }
        if (toResolve != null) {
            resolveNext(toResolve.first, toResolve.second)
        }
    }

    private fun onResolveDone(gen: Long) {
        val next: Pair<Long, NsdServiceInfo>?
        synchronized(lock) {
            if (gen != generation) return
            val item = resolveQueue.pollFirst()
            if (item == null) {
                resolving = false
                next = null
            } else {
                next = gen to item
            }
        }
        if (next != null) {
            resolveNext(next.first, next.second)
        }
    }

    private fun formatHostAddress(info: NsdServiceInfo): String? {
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val addrs = info.hostAddresses
            val ipv4 = addrs.firstOrNull { it is Inet4Address }?.hostAddress
            if (ipv4 != null) return ipv4
            // Хост слухає dual-stack IPv6/IPv4; зберігаємо %zone для link-local IPv6.
            return addrs.firstOrNull()?.hostAddress
        }
        @Suppress("DEPRECATION")
        val addr = info.host ?: return null
        val raw = addr.hostAddress ?: return null
        return raw
    }

    private fun resolveNext(gen: Long, serviceInfo: NsdServiceInfo) {
        try {
            @Suppress("DEPRECATION")
            nsd.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                override fun onResolveFailed(info: NsdServiceInfo?, errorCode: Int) {
                    onResolveDone(gen)
                }

                override fun onServiceResolved(info: NsdServiceInfo) {
                    val ip = formatHostAddress(info)
                    val snapshot: List<DiscoveredHost>?
                    synchronized(lock) {
                        if (gen != generation) return
                        if (ip != null) {
                            val nameAttr = info.attributes["name"]?.decodeToString() ?: info.serviceName
                            val codecsAttr = info.attributes["codecs"]?.decodeToString() ?: "h264"
                            hosts[info.serviceName] = DiscoveredHost(
                                serviceName = info.serviceName,
                                displayName = nameAttr,
                                hostIp = ip,
                                controlPort = info.port,
                                codecs = codecsAttr
                            )
                            snapshot = hosts.values.toList()
                        } else {
                            snapshot = null
                        }
                    }
                    if (snapshot != null) {
                        onHostsChanged(snapshot)
                    }
                    onResolveDone(gen)
                }
            })
        } catch (_: Throwable) {
            onResolveDone(gen)
        }
    }

    private fun createListener(gen: Long): NsdManager.DiscoveryListener =
        object : NsdManager.DiscoveryListener {
            override fun onStartDiscoveryFailed(serviceType: String?, errorCode: Int) {
                synchronized(lock) {
                    if (gen != generation) return
                    discovering = false
                    activeListener = null
                }
            }

            override fun onStopDiscoveryFailed(serviceType: String?, errorCode: Int) {
                synchronized(lock) {
                    if (gen != generation) return
                    discovering = false
                    activeListener = null
                }
            }

            override fun onDiscoveryStarted(serviceType: String?) {
                synchronized(lock) {
                    if (gen != generation) return
                    discovering = true
                }
            }

            override fun onDiscoveryStopped(serviceType: String?) {
                synchronized(lock) {
                    if (gen != generation) return
                    discovering = false
                    activeListener = null
                }
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                synchronized(lock) {
                    if (gen != generation) return
                }
                enqueueResolve(serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val snapshot: List<DiscoveredHost>
                synchronized(lock) {
                    if (gen != generation) return
                    hosts.remove(serviceInfo.serviceName)
                    resolveQueue.removeAll { it.serviceName == serviceInfo.serviceName }
                    snapshot = hosts.values.toList()
                }
                onHostsChanged(snapshot)
            }
        }

    fun start() {
        val listener: NsdManager.DiscoveryListener
        val gen: Long
        synchronized(lock) {
            if (discovering) return
            generation++
            gen = generation
            discovering = true
            listener = createListener(gen)
            activeListener = listener
        }
        try {
            nsd.discoverServices("_remo._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (_: Throwable) {
            synchronized(lock) {
                if (gen == generation) {
                    discovering = false
                    activeListener = null
                }
            }
        }
    }

    fun stop() {
        val listenerToStop: NsdManager.DiscoveryListener?
        val hadHosts: Boolean
        synchronized(lock) {
            listenerToStop = activeListener
            activeListener = null
            discovering = false
            generation++
            resolveQueue.clear()
            resolving = false
            hadHosts = hosts.isNotEmpty()
            hosts.clear()
        }
        if (listenerToStop != null) {
            try {
                nsd.stopServiceDiscovery(listenerToStop)
            } catch (_: Throwable) {
            }
        }
        if (hadHosts) {
            onHostsChanged(emptyList())
        }
    }
}
