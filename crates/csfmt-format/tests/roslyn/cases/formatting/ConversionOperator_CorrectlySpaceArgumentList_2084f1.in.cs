
public unsafe class Test
{
    public static implicit operator System.Action<int> () => throw null;
}