public class C
{
    int x;
    ref int a { get { return ref x; } }

    void M()
    {
        a = a + 10;
    }
}