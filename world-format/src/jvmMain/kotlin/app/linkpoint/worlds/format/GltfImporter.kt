package app.linkpoint.worlds.format

import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.zip.Deflater
import java.util.zip.Inflater

/** JVM zlib implementation of the commonMain compression hooks. */
object JvmZlibCodec {
    val deflater: ZlibDeflater =
        ZlibDeflater { data ->
            val d = Deflater(Deflater.DEFAULT_COMPRESSION)
            try {
                d.setInput(data)
                d.finish()
                val out = ByteArrayOutputStream(data.size)
                val buf = ByteArray(4096)
                while (!d.finished()) {
                    val n = d.deflate(buf)
                    if (n > 0) out.write(buf, 0, n)
                }
                out.toByteArray()
            } finally {
                d.end()
            }
        }

    val inflater: ZlibInflater =
        ZlibInflater { data ->
            val inf = Inflater()
            try {
                inf.setInput(data)
                val out = ByteArrayOutputStream(data.size * 2)
                val buf = ByteArray(4096)
                while (!inf.finished()) {
                    val n = inf.inflate(buf)
                    if (n > 0) {
                        out.write(buf, 0, n)
                    } else if (inf.needsInput() || inf.needsDictionary()) {
                        break
                    }
                }
                out.toByteArray()
            } finally {
                inf.end()
            }
        }
}

data class GltfImportResult(
    val pkg: LpWorldPackage,
    val loss: LossReport,
)

/**
 * JVM entry point for importing glTF 2.0 (.glb) assets into classic .lpworld
 * packages using the pure-Kotlin GltfTranscoder and JVM zlib hooks.
 */
object GltfImporter {
    fun transcodeGlb(
        bytes: ByteArray,
        options: GltfImportOptions = GltfImportOptions(),
    ): GltfTranscodeResult = GltfTranscoder.transcode(bytes, JvmZlibCodec.deflater, options)

    fun importGlb(
        bytes: ByteArray,
        title: String,
        id: String = UUID.randomUUID().toString(),
        options: GltfImportOptions = GltfImportOptions(),
    ): GltfImportResult {
        val transcoded = transcodeGlb(bytes, options)
        val regionSize = options.regionSize
        val manifest =
            WorldManifest(
                id = id,
                kind = WorldKind.CLASSIC,
                title = title,
                description = "Imported from glTF 2.0 (.glb)",
                author = options.author,
                license = options.license,
                spawn =
                    Spawn(
                        listOf(regionSize[0] / 2.0, regionSize[1] / 2.0, maxOf(25.0, options.waterHeight + 2.0)),
                        listOf(regionSize[0] / 2.0 + 1.0, regionSize[1] / 2.0, maxOf(25.0, options.waterHeight + 2.0)),
                    ),
                classic = ClassicSpec(regionSize = regionSize, waterHeight = options.waterHeight),
            )
        val pkg =
            LpWorldPackage(
                manifest = manifest,
                scene = WorldScene(objects = transcoded.objects),
                entries = transcoded.assets,
            )
        return GltfImportResult(pkg = pkg, loss = transcoded.loss)
    }
}
