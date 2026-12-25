public class C
{
    public int a;
}

public class D
{
    C c;

    void M()
    {
        this.c.a = this.c.a + 10;
    }
}