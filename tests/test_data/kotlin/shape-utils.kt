package shapes

interface Surface {
    fun area(): Double
}

data class Rect(val width: Double, val height: Double) : Surface {
    override fun area(): Double = width * height
}

object Registry {
    val created = 0
}

enum class Kind { POLYGON, CIRCLE }

fun describe(surface: Surface): String {
    return "area=${surface.area()}"
}
