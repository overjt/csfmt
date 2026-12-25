public class C
{
    public int a;
}

public class D : C
{
    void M()
    {
        base.a = base.a + 10;
    }
}