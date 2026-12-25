public class A
{
    public int x;
}

public class C
{
    A a { get; }

    void M()
    {
        (a.x) = (a.x) + 10;
    }
}