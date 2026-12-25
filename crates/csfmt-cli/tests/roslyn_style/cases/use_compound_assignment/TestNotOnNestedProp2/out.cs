public class A
{
    public int x;
}

public class C
{
    A a { get; }

    void M()
    {
        this.a.x = this.a.x + 10;
    }
}